use super::{
    PREVIEW_LINE, TILE_HEADER, Viewer, bodied, pixels, whole_rows,
};
use super::board_picture::State;
use super::note_markdown::{self, DiagramResult, DiagramState, Document, Hit, Picture, Pictures, Row, height, last_top};
use super::web_files::{NoteImage, note_image_bytes, note_path};
use super::note_style::{self, SIDE, TOP};
use super::miniature::{Pen, Small, whole};
use super::note_mermaid::{Renderer, Theme};
use easl_desktop::{BoardObject, Frame, Kind, Link, MAX_NOTE_IMAGE_BYTES, NoteExcerpt, NoteKind, NoteLines, NotePlace, PreviewError, Scene, TransportError, note_bitmap, note_bitmap_size, note_excerpts, note_preview};
use gpui::{Context, Div, RenderImage, SharedString, Task, Window, div, prelude::*};
use smol::channel::{self, Receiver};
use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::{HashMap, HashSet},
    future::Future,
    hash::{DefaultHasher, Hash, Hasher},
    ops::RangeInclusive,
    sync::Arc,
    time::{Duration, Instant},
};

const PARALLEL: usize = 2;
const MAX_PICTURES: usize = 8;
const PICTURE_PIXELS: u32 = 4 * 1024 * 1024;
/// How many notes ask at once what they quote, so that those that quote the same file change together.
const QUOTING: usize = 8;
const CACHE_ENTRIES: usize = 32;
/// How much of a note shows at the most, in pixels of its text at 100%: more than a tile of any sensible
/// height has.
const MAX_VISIBLE: usize = 2720;
// Notes listed whole (at most 400 scalars) lay out in a few KiB each. They keep their own bound,
// so they never take or evict an entry a long note's full text needs.
const SHORT_ENTRIES: usize = 64;
const RETRY_INITIAL: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(4);

#[derive(Clone, Copy)]
pub(super) struct Layout {
    pub(super) rows: Frame,
    pub(super) width: u16,
    /// How many pixels of its text at 100% show.
    count: usize,
    /// How large its text is: the board's zoom times the note's content zoom, as if its tile were
    /// that much smaller.
    pub(super) scale: f64,
}

impl Layout {
    /// The rows of the note whose tile's `frame` on screen is at `zoom`, and which shows its text
    /// `content` times as large.
    pub(super) fn new(frame: Frame, zoom: f64, content: f64) -> Option<Self> {
        if !bodied(frame, zoom) {
            return None;
        }
        let scale = zoom * content;
        let room = frame.h - 2. - (TILE_HEADER + TOP) * zoom;
        let count = whole_rows(room, scale).min(MAX_VISIBLE);
        (count >= 1).then(|| Self {
            rows: Frame {
                x: frame.x + 1.,
                y: frame.y + 1. + (TILE_HEADER + TOP) * zoom,
                w: frame.w - 2.,
                h: count as f64 * scale,
            },
            width: ((frame.w / zoom - 2. - 2. * SIDE) / content + 1e-6) as u16,
            count,
            scale,
        })
    }
}

struct Content {
    /// The Markdown that the board does not list whole.
    whole: Option<Box<str>>,
    /// The lines of its Markdown, from when one is first pointed at.
    lines: OnceCell<NoteLines>,
    document: Arc<Document>,
    width: u16,
    /// The fonts that it is wrapped for.
    fonts: u32,
    rows: Vec<Row>,
    diagrams: Vec<DiagramState>,
    paths: Arc<[SharedString]>,
    reflows: u64,
    /// Whether it has fences that show code of files.
    quotes: bool,
    /// Whether they show it, as far as the host said.
    quoted: bool,
    /// The diagram that is drawn now, and the number of that render.
    rendering: Option<(usize, u64)>,
}

impl Content {
    fn new(markdown: &str, width: u16) -> Self {
        Self::from_document(Document::new(markdown), width, &Pictures::new())
    }

    fn from_document(document: Document, width: u16, pictures: &Pictures) -> Self {
        let rows = document.wrap_art(width, &[], pictures);
        let diagrams = document.diagrams(width).map(|_| DiagramState::Source).collect();
        let fonts = note_style::widths().version;
        let quotes = document.quotes();
        let mut seen = HashSet::new();
        let paths = document.images().filter(|path| note_path(path).is_some() && seen.insert(*path))
            .take(MAX_PICTURES).cloned().collect();
        Self { whole: None, lines: OnceCell::new(), document: Arc::new(document), width, fonts, rows, diagrams,
            paths, reflows: 0, quotes, quoted: false, rendering: None }
    }

    /// The lines of `markdown`, which this shows.
    fn lines(&self, markdown: &str) -> &NoteLines {
        self.lines.get_or_init(|| NoteLines::new(markdown, note_markdown::heads_table))
    }

    fn quote(&mut self, excerpts: &[Arc<NoteExcerpt>], pictures: &Pictures) {
        Arc::make_mut(&mut self.document).quote(excerpts);
        self.rendering = None;
        self.reflow(pictures);
    }

    fn reflow(&mut self, pictures: &Pictures) {
        self.reflows += 1;
        self.rows = self.document.wrap_art(self.width, &self.diagrams, pictures);
    }

    fn ready_diagram(&self) -> Option<usize> {
        if self.rendering.is_some() {
            return None;
        }
        self.diagrams.iter().position(|state| !matches!(state, DiagramState::Shown(_)))
    }
}

#[derive(Clone, Copy, Default)]
struct PictureDemand {
    width: u16,
    scale: f32,
}

#[derive(Default)]
struct Attachments {
    pictures: Pictures,
    wanted: PictureDemand,
    checked: Option<(Arc<[SharedString]>, PictureDemand)>,
    job: Option<(u64, Task<()>)>,
    version: Option<u64>,
}

impl Attachments {
    fn wants(&self, paths: &[SharedString]) -> bool {
        if paths.is_empty() {
            return false;
        }
        self.checked.as_ref().is_none_or(|(checked, demand)| {
            checked.as_ref() != paths || demand.width < self.wanted.width || demand.scale < self.wanted.scale
        })
    }

    fn invalidate(&mut self) {
        self.job = None;
        self.checked = None;
    }
}

async fn read_pictures(
    link: &Link, root: &str, paths: &[SharedString], old: &Pictures, demand: PictureDemand,
    revalidate: bool, released: &channel::Sender<Arc<RenderImage>>,
) -> Pictures {
    let mut pictures = Pictures::new();
    let mut left = PICTURE_PIXELS;
    for (i, path) in paths.iter().enumerate() {
        smol::future::yield_now().await;
        let quota = left / (paths.len() - i) as u32;
        let cached = old.get(path);
        let known = cached.filter(|picture| {
            let size = picture.image.size(0);
            let [w, h] = [size.width.0 as u32, size.height.0 as u32];
            let [wanted_w, wanted_h] = note_bitmap_size(picture.natural, demand.width, demand.scale, quota);
            w * h <= quota && w >= wanted_w && h >= wanted_h
        }).map(|picture| picture.stamp.as_str());

        let picture = if known.is_some() && !revalidate {
            cached.cloned()
        } else {
            let read = || note_image_bytes(link, root, path, MAX_NOTE_IMAGE_BYTES, known);
            let mut file = read().await;
            if file.is_err() {
                smol::Timer::after(RETRY_INITIAL).await;
                file = read().await;
            }
            match file {
                Ok(NoteImage::Unchanged) => cached.cloned(),
                Ok(NoteImage::Bytes(bytes, stamp)) => note_bitmap(&bytes, demand.width, demand.scale, quota).ok()
                    .map(|(image, natural)| Arc::new(Picture { image, natural, stamp, released: released.clone() })),
                Ok(NoteImage::Missing) => None,
                Err(_) => cached.map(|picture| {
                    let size = picture.image.size(0);
                    let [w, h] = [size.width.0 as u32, size.height.0 as u32];
                    if w * h <= quota {
                        return picture.clone();
                    }
                    let [w_fit, h_fit] = note_bitmap_size([w, h], u16::MAX, 1., quota);
                    let bgra = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(w, h, picture.image.as_bytes(0).unwrap()).unwrap();
                    let resized = image::imageops::resize(&bgra, w_fit, h_fit, image::imageops::FilterType::CatmullRom);
                    let image = Arc::new(RenderImage::new([image::Frame::new(resized)]));
                    Arc::new(Picture { image, natural: picture.natural, stamp: picture.stamp.clone(), released: released.clone() })
                }),
            }
        };
        if let Some(picture) = picture {
            let size = picture.image.size(0);
            left -= size.width.0 as u32 * size.height.0 as u32;
            pictures.insert(path.clone(), picture);
        }
    }
    pictures
}

/// What the fences of a note show of the files that they quote.
#[derive(Default)]
struct Quoted {
    /// None until the host said so. Empty if it does not say.
    excerpts: Option<Vec<Arc<NoteExcerpt>>>,
    /// Another for other excerpts.
    version: u64,
    /// Whether the excerpts are of what the note and the files were before.
    old: bool,
    /// The number of its latest read, and whether that is on its way.
    asked: u64,
    reading: bool,
}

/// The height of a tile `width` wide that shows all of the note at 100%, without a scroll.
pub(super) fn fitting_height(markdown: &str, width: f64, diagrams: &Renderer) -> f64 {
    let mut content = Content::new(markdown, (width.max(40.) - 2. - 2. * SIDE) as u16);
    if !content.diagrams.is_empty() {
        content.diagrams = content.document.diagrams(content.width)
            .map(|(source, width)| DiagramState::Shown(diagrams.render(source, width, Theme::Dark)))
            .collect();
        content.reflow(&Pictures::new());
    }
    TILE_HEADER + 2. * TOP + height(&content.rows).max(note_style::Style::of(NoteKind::Prose).line.into()) as f64
}

struct Prepared<'a> {
    rows: &'a [Row],
    first: usize,
}

type Loaded = Result<Content, PreviewError>;

struct Job {
    cancel: Option<Receiver<()>>,
    outcome: Receiver<Loaded>,
}

#[derive(Clone, Copy)]
enum Read {
    Ready(Duration),
    Pending { slot: usize, delay: Duration, picture_version: Option<u64> },
    Backoff { until: Instant, delay: Duration },
    Done,
}

struct Entry {
    rev: u64,
    /// Of the text that the board listed for it.
    text: u64,
    /// Listed cut short, so it reads its full text.
    long: bool,
    sample: u64,
    seen: u64,
    content: Option<Content>,
    visible: usize,
    scale: f64,
    offset: f64,
    /// How far under its first row the row is that stays where it is as the rows get another size.
    held: f64,
    /// The byte of its Markdown that shows at the top the next time.
    top: Option<usize>,
    /// Shows text that the board does not have yet: this version of it.
    draft: Option<u64>,
    read: Read,
    quoted: Quoted,
    attachments: Attachments,
}

fn text_key(text: Option<&str>) -> u64 {
    let mut key = DefaultHasher::new();
    text.hash(&mut key);
    key.finish()
}

/// `markdown` as the board lists it.
fn listed(markdown: &str) -> Cow<'_, str> {
    match markdown.char_indices().nth(400) {
        Some((end, _)) => format!("{}…", &markdown[..end]).into(),
        None => markdown.into(),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Scroll {
    Edge,
    Cap,
    Moved { repaint: bool },
}

impl Entry {
    fn new(object: &BoardObject, sample: u64, seen: u64) -> Self {
        Self {
            rev: object.rev,
            text: text_key(object.preview()),
            long: object.listed_start(),
            sample,
            seen,
            content: None,
            visible: 0,
            scale: 1.,
            offset: 0.,
            held: 0.,
            top: None,
            draft: None,
            read: if object.listed_start() { Read::Ready(RETRY_INITIAL) } else { Read::Done },
            quoted: Quoted { old: true, ..Quoted::default() },
            attachments: Attachments::default(),
        }
    }

    /// Whether to ask what its fences show, which the host knows of the text that it has.
    fn wants_quotes(&self) -> bool {
        self.quoted.old && self.draft.is_none() && matches!(self.read, Read::Done)
            && self.content.as_ref().is_some_and(|content| content.quotes)
    }

    fn quotes_late(&self) -> bool {
        self.quoted.reading || self.wants_quotes()
    }

    fn request(&mut self, retry_at: Option<Instant>) -> bool {
        if let Read::Backoff { until, delay } = self.read
            && retry_at.is_some_and(|now| now >= until)
        {
            self.read = Read::Ready(delay);
        }
        matches!(self.read, Read::Ready(_))
    }

    fn cancel(&mut self) -> Option<usize> {
        let Read::Pending { slot, delay, .. } = self.read else { return None };
        self.read = Read::Ready(delay);
        Some(slot)
    }

    fn see(&mut self, frame: u64) {
        if self.seen + 1 < frame {
            self.attachments.invalidate();
        }
        self.seen = frame;
    }

    fn finish(&mut self, result: Loaded, now: Instant) -> bool {
        let Read::Pending { delay, picture_version, .. } = self.read else { unreachable!("no pending note read") };
        self.read = Read::Done;
        match result {
            Ok(mut content) => {
                if self.attachments.version != picture_version {
                    content.reflow(&self.attachments.pictures);
                }
                self.content = Some(content);
            }
            Err(PreviewError::Transport(TransportError::ReplyTooLarge)) => {
                let content = self.content.as_mut().unwrap();
                Arc::make_mut(&mut content.document).mark_truncated();
                content.rendering = None;
                content.reflow(&self.attachments.pictures);
            }
            Err(PreviewError::Transport(
                TransportError::AmbiguousNote | TransportError::InvalidReply(_),
            )) => return false,
            Err(PreviewError::Transport(TransportError::Server { code, .. }))
                if matches!(code.as_str(), "not_found" | "invalid" | "invalid_params" | "unsupported" | "unknown_method") =>
            {
                return false;
            }
            Err(_) => {
                self.read = Read::Backoff { until: now + delay, delay: (delay * 2).min(RETRY_MAX) };
                return false;
            }
        }
        true
    }

    fn prepare(&mut self, markdown: &str, layout: Layout) -> Option<Prepared<'_>> {
        if self.content.is_none() {
            let document = if self.long { Document::excerpt(markdown) } else { Document::new(markdown) };
            self.content = Some(Content::from_document(document, layout.width, &self.attachments.pictures));
        }
        let content = self.content.as_mut().unwrap();
        let pictures = &mut self.attachments.pictures;
        if content.paths.is_empty() && self.draft.is_none() && matches!(self.read, Read::Done) && !pictures.is_empty() {
            pictures.clear();
            self.attachments.checked = None;
            self.attachments.version = None;
        }
        // The text changed, and what it quotes mostly did not.
        if content.quotes && !std::mem::replace(&mut content.quoted, true) && let Some(excerpts) = &self.quoted.excerpts {
            content.quote(excerpts, pictures);
        }
        if let Some(top) = self.top.take() {
            self.offset = content.document.row_of(top, content.width, &content.diagrams, pictures) as f64;
        }
        let held = std::mem::take(&mut self.held);
        let set = (layout.width, note_style::widths().version);
        let anew = (content.width, content.fonts) != set;
        if anew || held != 0. {
            let place = note_markdown::place(&content.rows, self.offset + held / self.scale);
            if anew {
                (content.width, content.fonts) = set;
                content.rendering = None;
                for state in &mut content.diagrams {
                    if let DiagramState::Shown(drawn) = state {
                        *state = DiagramState::Old(drawn.clone());
                    }
                }
                content.reflow(pictures);
            }
            self.offset = (note_markdown::row_at(&content.rows, place) - held / layout.scale).max(0.);
        }
        self.visible = layout.count;
        self.scale = layout.scale;
        let rows = &content.rows;
        let offset = self.offset.min(last_top(rows, layout.count) as f64);
        if matches!(self.read, Read::Done) {
            self.offset = offset;
        }
        (!rows.is_empty()).then_some(Prepared { rows, first: offset as usize })
    }

    fn scroll(&mut self, delta: f64) -> Scroll {
        let Some(content) = self.content.as_ref() else { return Scroll::Edge };
        let max = last_top(&content.rows, self.visible) as f64;
        let current = self.offset.min(max);
        let next = (current + delta * PREVIEW_LINE / self.scale).clamp(0., max);
        if next != current {
            self.offset = next;
            Scroll::Moved { repaint: next as usize != current as usize }
        } else if delta > 0. && content.rows.last().is_some_and(Row::is_footer) {
            Scroll::Cap
        } else {
            Scroll::Edge
        }
    }
}

type ReleasedPictures = (channel::Sender<Arc<RenderImage>>, Receiver<Arc<RenderImage>>);

#[derive(Default)]
pub(super) struct NoteTiles {
    pub(super) link: Option<Link>,
    /// How many more notes than a window it may hold at once.
    pub(super) extra: usize,
    /// Those that are drawn in parts which show all of it together, so that none needs a scroll bar.
    pub(super) whole: HashSet<String>,
    scope: Option<(u64, u64, String, Option<String>, String)>,
    sample: u64,
    frame: u64,
    completion_frame: u64,
    waiting_for_slot: bool,
    entries: HashMap<String, Entry>,
    /// The place that a note goes to once it is in view.
    pending_top: Option<(String, usize)>,
    jobs: [Option<Job>; PARALLEL],
    mermaid: Arc<Renderer>,
    renders: usize,
    render_serial: u64,
    /// How many notes' excerpts are read now.
    quoting: usize,
    quote_serial: u64,
    picture_serial: u64,
    released_pictures: OnceCell<ReleasedPictures>,
}

impl NoteTiles {
    pub(super) fn idle(&self) -> bool {
        self.jobs.iter().all(Option::is_none) && self.quoting == 0
            && self.entries.values().all(|entry| entry.attachments.job.is_none())
    }

    pub(super) fn draws_diagrams(&self) -> bool {
        self.renders > 0
    }

    /// What a picture shows of the note `id`, and all of its rows.
    pub(super) fn pictured(&self, id: &str) -> (State, usize) {
        let Some(entry) = self.entries.get(id) else { return (State::LATE, 0) };
        let state = match entry.read {
            Read::Done if entry.quotes_late() || self.pictures_late(entry) => State::LATE,
            Read::Done => State::Rendered,
            Read::Backoff { .. } => State::Failed("the note could not be read".into()),
            Read::Ready(_) | Read::Pending { .. } => State::LATE,
        };
        (state, entry.content.as_ref().map_or(0, |content| height(&content.rows)))
    }

    /// The first row that shows.
    pub(super) fn offset(&self, id: &str) -> Option<f64> {
        self.entries.get(id).map(|entry| entry.offset)
    }

    pub(super) fn scroll_to(&mut self, id: &str, row: f64) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.offset = row;
        }
    }

    pub(super) fn sync(&mut self, link: u64, sample: u64, scene: Option<&Scene>) {
        let scope = scene.map(|s| (link, s.epoch, s.board.as_str(), s.opening.as_deref(), s.root.as_str()));
        if self.scope.as_ref().map(|(link, epoch, board, opening, root)| {
            (*link, *epoch, board.as_str(), opening.as_deref(), root.as_str())
        }) != scope {
            self.scope = scene.map(|s| (link, s.epoch, s.board.clone(), s.opening.clone(), s.root.clone()));
            self.entries.clear();
            for job in self.jobs.iter_mut().flatten() {
                job.cancel = None;
            }
        } else if self.sample != sample && !self.entries.is_empty() {
            if let Some(scene) = scene {
                for object in scene.on_board().filter(|o| o.kind == Kind::Note && o.preview().is_some()) {
                    let Some(entry) = self.entries.get_mut(&object.id) else { continue };
                    if entry.rev != object.rev {
                        if let Some(slot) = entry.cancel() {
                            self.jobs[slot].as_mut().unwrap().cancel = None;
                        }
                        let fresh = Entry::new(object, sample, entry.seen);
                        // A move or a zoom leaves the text as it is.
                        let content = entry.content.take().filter(|_| entry.text == fresh.text);
                        let mut attachments = std::mem::take(&mut entry.attachments);
                        if content.is_none() {
                            attachments.job = None;
                        }
                        // What was read of it before is the rest of what the board lists now.
                        let read = if content.as_ref().is_some_and(|content| content.whole.is_some()) && entry.draft.is_some() {
                            Read::Done
                        } else {
                            fresh.read
                        };
                        let quoted = Quoted { old: true, ..std::mem::take(&mut entry.quoted) };
                        *entry = Entry {
                            quoted, content, attachments, visible: entry.visible, scale: entry.scale, offset: entry.offset, held: entry.held,
                            top: entry.top, read, ..fresh
                        };
                    }
                    entry.sample = sample;
                }
            }
            self.entries.retain(|_, entry| {
                if entry.sample == sample {
                    return true;
                }
                if let Some(slot) = entry.cancel() {
                    self.jobs[slot].as_mut().unwrap().cancel = None;
                }
                false
            });
        }
        self.sample = sample;
    }

    pub(super) fn begin<'a>(
        &mut self, object_count: usize, candidates: impl Iterator<Item = &'a BoardObject>,
        visible: impl Fn(&BoardObject) -> bool,
    ) {
        self.frame += 1;
        self.waiting_for_slot = false;
        if !self.entries.is_empty() && self.entries.len() + object_count > CACHE_ENTRIES {
            // Pin visible entries before admitting new ones, regardless of painting order.
            for object in candidates {
                if let Some(entry) = self.entries.get_mut(&object.id) && visible(object) {
                    entry.see(self.frame);
                }
            }
            for entry in self.entries.values_mut().filter(|entry| entry.seen != self.frame) {
                if let Some(slot) = entry.cancel() {
                    self.jobs[slot].as_mut().unwrap().cancel = None;
                }
            }
        }
    }

    /// The tile `id` is in view, though this frame does not draw it.
    pub(super) fn keep(&mut self, id: &str) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.see(self.frame);
        }
    }

    fn admit(&mut self, object: &BoardObject) -> Option<&mut Entry> {
        if self.entries.contains_key(&object.id) {
            let entry = self.entries.get_mut(&object.id).unwrap();
            entry.see(self.frame);
            return Some(entry);
        }
        let long = object.listed_start();
        let bound = self.extra + if long { CACHE_ENTRIES } else { SHORT_ENTRIES };
        let same_kind_full = self.entries.values().filter(|entry| entry.long == long).count() >= bound;
        if same_kind_full || self.entries.len() >= CACHE_ENTRIES + SHORT_ENTRIES + 2 * self.extra {
            let evictable = |entry: &Entry| {
                (!same_kind_full || entry.long == long) && entry.seen != self.frame && !matches!(entry.read, Read::Pending { .. })
            };
            let oldest = self.entries.values().filter(|entry| evictable(entry)).map(|entry| entry.seen).min()?;
            self.entries.extract_if(|_, entry| evictable(entry) && entry.seen == oldest).next();
        }
        let entry = self.entries.entry(object.id.clone()).or_insert_with(|| {
            let mut entry = Entry::new(object, self.sample, self.frame);
            if self.scope.is_none() {
                entry.read = Read::Done;
            }
            entry.top = self.pending_top.take_if(|(id, _)| *id == object.id).map(|(_, top)| top);
            entry
        });
        Some(entry)
    }

    /// `draft` is its text that the board does not have yet, and which version of it that is. Tab goes to
    /// its links if it is `selected`.
    pub(super) fn observe(
        &mut self, object: &BoardObject, draft: Option<(&str, u64)>, layout: Layout, density: f32, selected: bool, cx: &Context<Viewer>,
    ) -> (Option<Div>, bool) {
        let (zoom, bar) = (layout.scale / object.content_zoom, !self.whole.contains(&object.id));
        if let Some((markdown, version)) = draft
            && let Some(entry) = self.admit(object)
        {
            if entry.draft != Some(version) {
                if let Some(slot) = entry.cancel() {
                    self.jobs[slot].as_mut().unwrap().cancel = None;
                }
                let entry = self.entries.get_mut(&object.id).unwrap();
                entry.text = text_key(Some(&listed(markdown)));
                entry.attachments.job = None;
                let content = Content::from_document(Document::new(markdown), layout.width, &entry.attachments.pictures);
                entry.content = Some(Content { whole: Some(markdown.into()), ..content });
                entry.draft = Some(version);
                entry.read = Read::Done;
            }
        } else if let Some(entry) = self.entries.get_mut(&object.id)
            && entry.draft.take().is_some()
            && entry.text != text_key(object.preview())
        {
            // It is not what the board has after all.
            let attachments = std::mem::take(&mut entry.attachments);
            *entry = Entry { offset: entry.offset, attachments, ..Entry::new(object, self.sample, self.frame) };
        }
        let (preview, wanted) = self.prepare_at(object, layout, density);
        let body = preview.map(|preview| {
            div().pt(pixels(TOP * zoom)).child(note_markdown::paint(
                preview.rows, preview.first, layout.count, layout.rows.h, [zoom, layout.scale].map(|zoom| zoom as f32),
                bar, Some((&object.id, selected, cx)),
            ))
        });
        (body, wanted)
    }

    /// Draws the note in the picture of its tile, once it has its whole text.
    pub(super) fn draw_small(&mut self, object: &BoardObject, pen: &mut Pen<'_>, density: f32) -> Small<()> {
        let content = object.content_zoom;
        let Some(layout) = Layout::new(whole(object), 1., content) else { return Small::Drawn };
        let loads = self.scope.is_some();
        if let Some(rows) = self.prepare_at(object, layout, density).0 {
            let top = 1. + pen.whole(TILE_HEADER) + pen.whole(TOP);
            note_markdown::draw_small(rows.rows, rows.first, layout.count, [1., top], content, pen);
        } else if object.preview().is_some() && !self.entries.contains_key(&object.id) {
            return Small::Waits(None);
        }
        let Some(entry) = self.entries.get(&object.id) else { return Small::Drawn };
        let undrawn = |state: &DiagramState| !matches!(state, DiagramState::Shown(_));
        match entry.read {
            Read::Ready(_) if loads => Small::Waits(Some(())),
            Read::Pending { .. } => Small::Waits(None),
            _ if loads && (entry.quotes_late() || self.pictures_late(entry)) => Small::Waits(None),
            _ if entry.content.as_ref().is_some_and(|content| content.diagrams.iter().any(undrawn)) => Small::Waits(None),
            _ => Small::Drawn,
        }
    }

    #[cfg(test)]
    fn prepare(&mut self, object: &BoardObject, layout: Layout) -> (Option<Prepared<'_>>, bool) {
        self.prepare_at(object, layout, 1.)
    }

    fn prepare_at(&mut self, object: &BoardObject, layout: Layout, density: f32) -> (Option<Prepared<'_>>, bool) {
        let Some(markdown) = object.preview() else {
            return (None, false);
        };
        let retry_at = (self.frame != self.completion_frame).then(Instant::now);
        let Some(entry) = self.admit(object) else { return (None, false) };
        let wanted = entry.request(retry_at);
        entry.attachments.wanted = PictureDemand {
            width: layout.width.saturating_add(15) & !15,
            scale: ((layout.scale as f32 * density * 8.).ceil() / 8.).min(2048.),
        };
        (entry.prepare(markdown, layout), wanted)
    }

    pub(super) fn wants_diagram(&self, object: &BoardObject, can_read: bool) -> bool {
        self.entries.get(&object.id).is_some_and(|entry| {
            entry.seen == self.frame && (!can_read || matches!(entry.read, Read::Done))
                && entry.content.as_ref().and_then(Content::ready_diagram).is_some()
        })
    }

    pub(super) fn start_diagram(
        &mut self, object: &BoardObject, window: &mut Window, cx: &mut Context<Viewer>,
    ) -> bool {
        if self.renders == PARALLEL {
            return false;
        }
        let entry = self.entries.get_mut(&object.id).unwrap();
        let content = entry.content.as_mut().unwrap();
        let index = content.ready_diagram().unwrap();
        let (source, width) = content.document.diagrams(content.width).nth(index).unwrap();
        let (source, renderer) = (source.clone(), self.mermaid.clone());
        self.render_serial += 1;
        let serial = self.render_serial;
        content.rendering = Some((index, serial));
        self.renders += 1;
        let id = object.id.clone();
        let layout = content.document.clone();
        let mut diagrams = content.diagrams.clone();
        let pictures = entry.attachments.pictures.clone();
        let tile_width = content.width;
        let render = cx.background_executor().spawn(async move {
            let result = renderer.render(&source, width, Theme::Dark);
            diagrams[index] = DiagramState::Shown(result.clone());
            (result, layout.wrap_art(tile_width, &diagrams, &pictures))
        });
        cx.spawn_in(window, async move |this, cx| {
            let (result, rows) = render.await;
            let _ = this.update_in(cx, |viewer, _, cx| {
                viewer.sync_note_previews();
                if viewer.notes.finish_diagram(&id, index, serial, result, rows) {
                    cx.notify();
                }
            });
        }).detach();
        true
    }

    fn finish_diagram(&mut self, id: &str, index: usize, serial: u64, result: DiagramResult, rows: Vec<Row>) -> bool {
        self.renders -= 1;
        if let Some(content) = self.entries.get_mut(id).and_then(|entry| entry.content.as_mut())
            && content.rendering == Some((index, serial))
        {
            content.rendering = None;
            content.diagrams[index] = DiagramState::Shown(result);
            content.rows = rows;
            content.reflows += 1;
        }
        self.scope.is_some()
    }

    fn can_read_pictures(&self) -> bool {
        self.scope.as_ref().is_some_and(|(_, _, _, _, root)| !root.is_empty())
            && self.link.as_ref().is_some_and(|link| match link {
                #[cfg(unix)]
                Link::Socket(_) => true,
                Link::Relay(relay) => relay.ssh_endpoint().is_some(),
            })
    }

    fn pictures_late(&self, entry: &Entry) -> bool {
        self.can_read_pictures() && entry.draft.is_none() && entry.content.as_ref()
            .is_some_and(|content| entry.attachments.wants(&content.paths))
    }

    pub(super) fn wants_pictures(&self, object: &BoardObject) -> bool {
        self.entries.get(&object.id).is_some_and(|entry| {
            entry.seen == self.frame && entry.attachments.job.is_none() && matches!(entry.read, Read::Done)
                && self.pictures_late(entry)
        })
    }

    pub(super) fn start_pictures(&mut self, board: &Scene, object: &BoardObject, window: &mut Window, cx: &mut Context<Viewer>) -> bool {
        if self.entries.values().filter(|entry| entry.attachments.job.is_some()).take(PARALLEL).count() == PARALLEL {
            return false;
        }
        self.picture_serial += 1;
        let serial = self.picture_serial;
        let id = object.id.clone();
        let entry = self.entries.get_mut(&id).unwrap();
        let content = entry.content.as_ref().unwrap();
        let paths = content.paths.clone();
        let (document, diagrams, width, reflows) =
            (content.document.clone(), content.diagrams.clone(), content.width, content.reflows);
        let old = entry.attachments.pictures.clone();
        let demand = entry.attachments.wanted;
        let revalidate = entry.attachments.checked.is_none();
        let root = board.root.clone();
        let link = self.link.as_ref().unwrap().clone();
        let released = self.released_pictures.get_or_init(channel::unbounded).0.clone();
        let read = cx.background_executor().spawn({
            let paths = paths.clone();
            let document = document.clone();
            async move {
                let pictures = read_pictures(&link, &root, &paths, &old, demand, revalidate, &released).await;
                let rows = (pictures.len() != old.len() || pictures.iter().any(|(path, picture)| {
                    old.get(path).is_none_or(|old| !Arc::ptr_eq(old, picture))
                })).then(|| document.wrap_art(width, &diagrams, &pictures));
                (pictures, rows)
            }
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let (pictures, rows) = read.await;
            let _ = this.update_in(cx, |viewer, _, cx| {
                viewer.sync_note_previews();
                let Some(entry) = viewer.notes.entries.get_mut(&id).filter(|entry| {
                    entry.attachments.job.as_ref().is_some_and(|(current, _)| *current == serial)
                }) else { return };
                entry.attachments.job = None;
                entry.attachments.checked = Some((paths, demand));
                if let Some(rows) = rows {
                    let content = entry.content.as_mut().unwrap();
                    let place = note_markdown::place(&content.rows, entry.offset);
                    entry.attachments.pictures = pictures;
                    entry.attachments.version = Some(serial);
                    content.rendering = None;
                    if Arc::ptr_eq(&content.document, &document) && content.reflows == reflows {
                        content.rows = rows;
                        content.reflows += 1;
                    } else {
                        content.reflow(&entry.attachments.pictures);
                    }
                    entry.offset = note_markdown::row_at(&content.rows, place);
                }
                cx.notify();
            });
        });
        entry.attachments.job = Some((serial, task));
        true
    }

    pub(super) fn release_pictures(&self, window: &mut Window) {
        if let Some((_, released)) = self.released_pictures.get() {
            while let Ok(image) = released.try_recv() {
                let _ = window.drop_image(image);
            }
        }
    }

    pub(super) fn wants_quotes(&self, object: &BoardObject) -> bool {
        self.entries.get(&object.id).is_some_and(|entry| {
            entry.seen == self.frame && !entry.quoted.reading && entry.wants_quotes()
        })
    }

    /// When the note `id` had its turn, for those that wait the longest to be first: a file that is written all
    /// the time leaves the others none.
    pub(super) fn quotes_asked(&self, id: &str) -> u64 {
        self.entries.get(id).map_or(0, |entry| entry.quoted.asked)
    }

    /// Asks the host what the fences of a note show.
    pub(super) fn start_quotes(&mut self, board: &Scene, object: &BoardObject, window: &mut Window, cx: &mut Context<Viewer>) -> bool {
        if self.quoting == QUOTING {
            return false;
        }
        let (link, id) = (self.link.as_ref().unwrap().clone(), object.id.clone());
        let (board, opening) = (board.board.clone(), board.opening.clone());
        self.quote_serial += 1;
        self.quoting += 1;
        let serial = self.quote_serial;
        let quoted = &mut self.entries.get_mut(&id).unwrap().quoted;
        (quoted.asked, quoted.reading, quoted.old) = (serial, true, false);
        let read = cx.background_executor().spawn({
            let id = id.clone();
            async move { note_excerpts(&link, &board, opening.as_deref(), &id).await }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let again = !matches!(result, Ok(_) | Err(TransportError::Server { .. }));
            let _ = this.update_in(cx, |viewer, _, cx| {
                viewer.sync_note_previews();
                if viewer.notes.finish_quotes(&id, serial, result) {
                    cx.notify();
                }
            });
            if again {
                cx.background_executor().timer(RETRY_MAX).await;
                let _ = this.update(cx, |viewer, cx| {
                    if viewer.notes.reread_quotes(&id) {
                        cx.notify();
                    }
                });
            }
        }).detach();
        true
    }

    fn finish_quotes(&mut self, id: &str, serial: u64, result: Result<Vec<Arc<NoteExcerpt>>, TransportError>) -> bool {
        // Another note may wait for its turn.
        let waited = self.quoting == QUOTING;
        self.quoting -= 1;
        let Some(entry) = self.entries.get_mut(id).filter(|entry| entry.quoted.reading && entry.quoted.asked == serial) else { return waited };
        entry.quoted.reading = false;
        let excerpts = match result {
            Ok(excerpts) => excerpts,
            // A host that cannot say leaves the fences with the text that the note has for them.
            Err(TransportError::Server { .. }) if entry.quoted.excerpts.is_none() => Vec::new(),
            Err(_) => return waited,
        };
        if entry.quoted.excerpts.as_ref() == Some(&excerpts) {
            return waited || entry.quoted.old;
        }
        if let Some(content) = &mut entry.content {
            let place = note_markdown::place(&content.rows, entry.offset);
            content.quote(&excerpts, &entry.attachments.pictures);
            content.quoted = true;
            entry.offset = note_markdown::row_at(&content.rows, place);
        }
        let mut version = DefaultHasher::new();
        excerpts.hash(&mut version);
        (entry.quoted.version, entry.quoted.excerpts) = (version.finish(), Some(excerpts));
        true
    }

    /// The files whose code the note `id` shows, on the board's host.
    pub(super) fn files(&self, id: &str) -> impl Iterator<Item = &str> {
        self.entries.get(id).and_then(|entry| entry.quoted.excerpts.as_ref()).into_iter().flatten()
            .filter_map(|excerpt| excerpt.file.as_deref())
    }

    /// Another for each thing that a note shows of files.
    pub(super) fn version(&self, id: &str) -> Option<u64> {
        let entry = self.entries.get(id)?;
        let quote = entry.quoted.excerpts.as_ref().map(|_| entry.quoted.version);
        let picture = entry.attachments.version;
        match (quote, picture) {
            (Some(quote), Some(picture)) => Some(quote ^ picture),
            (quote, picture) => quote.or(picture),
        }
    }

    pub(super) fn reread_quotes(&mut self, id: &str) -> bool {
        self.entries.get_mut(id).filter(|entry| entry.content.as_ref().is_some_and(|content| content.quotes))
            .map(|entry| entry.quoted.old = true).is_some()
    }

    /// Recheck an attachment if another visible tile already watches its file.
    pub(super) fn reread_attachments_at(&mut self, root: &str, file: &str) -> Option<bool> {
        use std::path::Path;
        let root = Path::new(root);
        let mut ready = true;
        let mut found = false;
        for entry in self.entries.values_mut().filter(|entry| entry.seen == self.frame) {
            if entry.content.as_ref().is_some_and(|content| content.paths.iter().any(|source| {
                note_path(source).is_some_and(|path| root.join(path.as_ref()) == Path::new(file))
            })) {
                found = true;
                // Let a pending read finish before advancing the file watch's stamp.
                if entry.attachments.job.is_some() {
                    ready = false;
                } else {
                    entry.attachments.invalidate();
                }
            }
        }
        found.then_some(ready)
    }

    /// The files may all be others by now, as no one watched them.
    pub(super) fn reread_all(&mut self) {
        for entry in self.entries.values_mut() {
            entry.quoted.old = true;
            entry.attachments.invalidate();
        }
    }

    pub(super) fn pause_pictures(&mut self) {
        for entry in self.entries.values_mut() {
            entry.attachments.job = None;
        }
    }

    pub(super) fn cancel_hidden(&mut self) {
        for entry in self.entries.values_mut() {
            if entry.seen == self.frame {
                continue;
            }
            entry.attachments.job = None;
            if let Some(slot) = entry.cancel() {
                self.jobs[slot].as_mut().unwrap().cancel = None;
            }
        }
    }

    pub(super) fn start(
        &mut self,
        board: &Scene,
        object: &BoardObject,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) -> bool {
        let Some(slot) = self.jobs.iter().position(Option::is_none) else {
            self.waiting_for_slot = true;
            return false;
        };
        let rev = object.rev;
        let id = object.id.clone();
        let entry = self.entries.get_mut(&id).unwrap();
        let Read::Ready(delay) = entry.read else { unreachable!("only start requested notes") };
        let width = entry.content.as_ref().unwrap().width;
        let pictures = entry.attachments.pictures.clone();
        let prefix = object.preview().unwrap().strip_suffix('…').unwrap().to_owned();
        let link = self.link.as_ref().unwrap().clone();
        let board = board.board.clone();
        let (canceled, cancel) = channel::bounded::<()>(1);
        let (send, outcome) = channel::bounded(1);
        entry.read = Read::Pending { slot, delay, picture_version: entry.attachments.version };
        self.jobs[slot] = Some(Job { cancel: Some(cancel), outcome: outcome.clone() });
        cx.background_executor().spawn({
            let id = id.clone();
            async move {
                let result = note_preview(&link, &board, &id, rev, canceled.closed()).await
                    .and_then(|note| {
                        // object.get cannot name the opening. Don't cache text unlike this snapshot.
                        if note.markdown.len() <= prefix.len() || !note.markdown.starts_with(&prefix) {
                            return Err(PreviewError::Invalid("note preview changed since board snapshot"));
                        }
                        let content = Content::from_document(Document::new(&note.markdown), width, &pictures);
                        Ok(Content { whole: Some(note.markdown.as_str().into()), ..content })
                    });
                let _ = send.try_send(result);
            }
        }).detach();
        cx.spawn_in(window, async move |this, cx| {
            let result = outcome.recv().await;
            let _ = this.update_in(cx, |viewer, _, cx| {
                viewer.sync_note_previews();
                if viewer.notes.complete(slot, &id, result, Instant::now()) {
                    cx.notify();
                }
            });
        }).detach();
        true
    }

    fn complete(
        &mut self,
        slot: usize,
        id: &str,
        result: Result<Loaded, channel::RecvError>,
        now: Instant,
    ) -> bool {
        let mut repaint = self.waiting_for_slot;
        if self.jobs[slot].take().unwrap().cancel.is_some() {
            let result = result.unwrap_or(Err(PreviewError::Invalid("note preview worker closed")));
            repaint |= self.entries.get_mut(id).unwrap().finish(result, now);
        }
        if repaint && self.scope.is_some() {
            // Completion frames may drain queued reads, but cannot start retries.
            self.completion_frame = self.frame + 1;
            return true;
        }
        false
    }

    /// What of the Markdown of `object` is at `at` on screen, where `layout` shows it.
    pub(super) fn hit(&self, object: &BoardObject, layout: Layout, [x, y]: [f64; 2], window: &Window) -> Option<Hit> {
        let (content, markdown) = self.shown(object)?;
        let first = self.entries[&object.id].offset as usize;
        let y = first as f64 + (y - layout.rows.y) / layout.scale;
        // The space beside the text is the tile's, whatever its content zoom.
        let x = (x - layout.rows.x - SIDE * layout.scale / object.content_zoom) / layout.scale;
        let pictures = &self.entries[&object.id].attachments.pictures;
        Some(match content.document.hit(markdown, content.width, (&content.diagrams, pictures), [x as f32, y as f32], window) {
            Hit::Text(at, top) => Hit::Text(at, top - first as f32),
            task => task,
        })
    }

    /// The block of `object` at `at` on screen, where `layout` shows it, with the Markdown that it is in and
    /// the lines of that.
    pub(super) fn block_at<'a>(
        &'a self, object: &'a BoardObject, layout: Layout, at: [f64; 2],
    ) -> Option<(&'a str, &'a NoteLines, NotePlace)> {
        let (content, markdown) = self.shown(object).filter(|_| layout.rows.contains(at))?;
        let y = self.entries[&object.id].offset.floor() + (at[1] - layout.rows.y) / layout.scale;
        let lines = content.lines(markdown);
        let line = content.document.line_at(lines, &content.rows, y)?;
        Some((markdown, lines, lines.place(line)?))
    }

    /// Where of `lines` of its Markdown those that show are on screen.
    pub(super) fn frame_of(&self, object: &BoardObject, layout: Layout, lines: &RangeInclusive<usize>) -> Option<Frame> {
        const EDGE: f64 = 6.;
        let (content, markdown) = self.shown(object)?;
        let span = content.document.span(content.lines(markdown), &content.rows, lines)?;
        let first = self.entries[&object.id].offset.floor();
        let [top, bottom] = [span.start as f64 - 2., span.end as f64 + 2.]
            .map(|at| ((at - first) * layout.scale).clamp(0., layout.rows.h));
        let side = (SIDE - EDGE) * layout.scale / object.content_zoom;
        Some(Frame { x: layout.rows.x + side, y: layout.rows.y + top, w: layout.rows.w - 2. * side, h: bottom - top })
    }

    /// The whole Markdown of `object`, if the board lists it or it was read.
    pub(super) fn markdown<'a>(&'a self, object: &'a BoardObject) -> Option<&'a str> {
        if object.listed_start() { Some(self.shown(object)?.1) } else { object.preview() }
    }

    fn shown<'a>(&'a self, object: &'a BoardObject) -> Option<(&'a Content, &'a str)> {
        let entry = self.entries.get(&object.id).filter(|entry| entry.rev == object.rev)?;
        let content = entry.content.as_ref()?;
        Some((content, content.whole.as_deref().or_else(|| object.preview().filter(|_| !entry.long))?))
    }

    /// Whether all of the note shows.
    pub(super) fn shows_all(&self, id: &str) -> bool {
        self.entries.get(id).is_none_or(|entry| {
            entry.content.as_ref().is_none_or(|content| height(&content.rows) <= entry.visible)
        })
    }

    /// Shows the note from the byte `top` of its Markdown on, also one that was not in view yet.
    pub(super) fn show_from(&mut self, id: &str, top: usize) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.top = Some(top);
        } else {
            self.pending_top = Some((id.to_owned(), top));
        }
    }

    pub(super) fn scroll(&mut self, id: &str, rev: u64, delta: f64) -> Scroll {
        self.entries.get_mut(id).filter(|entry| entry.rev == rev)
            .map_or(Scroll::Edge, |entry| entry.scroll(delta))
    }

    /// The first pixel of its text that shows, how many do, and the most that the first can be, if it
    /// scrolls.
    pub(super) fn scrolled(&self, id: &str, rev: u64) -> Option<[f64; 3]> {
        let entry = self.entries.get(id).filter(|entry| entry.rev == rev)?;
        let most = last_top(&entry.content.as_ref()?.rows, entry.visible) as f64;
        (most > 0. && !self.whole.contains(id)).then(|| [entry.offset.min(most), entry.visible as f64, most])
    }

    /// Has what is `y` pixels under the first row stay where it is as the note's text gets another size.
    pub(super) fn hold(&mut self, id: &str, y: f64) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.held = y.max(0.);
        }
    }

    pub(super) fn retry_due(&self, id: &str, rev: u64) -> bool {
        self.entries.get(id).is_some_and(|entry| {
            entry.rev == rev && matches!(entry.read, Read::Backoff { until, .. } if Instant::now() >= until)
        })
    }

    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        self.pause_pictures();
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
mod tests {
    use super::*;
    use easl_desktop::NoteBlock;
    use serde_json::json;

    fn scene(markdown: &str, count: usize, rev: u64, opening: &str) -> Scene {
        let objects = (0..count).map(|i| json!({
            "id": format!("obj_{i:03}"), "type": "note", "rev": rev, "z": i,
            "frame": {"x": 0, "y": 0, "w": 190, "h": 90}, "props": {"markdown": markdown}
        })).collect::<Vec<_>>();
        let snapshot = json!({
            "board": "brd_test", "root": "/test", "opening": opening, "revision": rev, "objects": objects,
        });
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    fn layout(w: f64, h: f64) -> Layout {
        Layout::new(Frame { x: 0., y: 0., w, h }, 1., 1.).unwrap()
    }

    fn pending(tiles: &mut NoteTiles, id: &str) -> channel::Sender<Loaded> {
        let entry = tiles.entries.get_mut(id).unwrap();
        let Read::Ready(delay) = entry.read else { panic!("note is not ready to fetch") };
        let (_, cancel) = channel::bounded(1);
        let (send, outcome) = channel::bounded(1);
        assert!(tiles.jobs[0].is_none());
        tiles.jobs[0] = Some(Job { cancel: Some(cancel), outcome });
        entry.read = Read::Pending { slot: 0, delay, picture_version: entry.attachments.version };
        send
    }

    #[test]
    fn a_full_note_keeps_an_image_loaded_while_the_text_was_pending() {
        let prefix = "![Chart](chart.png)\n\n";
        let start = format!("{prefix}{}", "x".repeat(400 - prefix.len()));
        let board = scene(&format!("{start}…"), 1, 1, "one");
        let object = &board.objects[0];
        let mut tiles = NoteTiles::default();
        let layout = layout(320., 300.);
        tiles.sync(1, 1, Some(&board));
        tiles.begin(1, board.objects.iter(), |_| true);
        assert!(tiles.prepare(object, layout).1);
        let _send = pending(&mut tiles, &object.id);

        let full = Content::new(&format!("{start}\n\nEnd of note."), layout.width);
        let text_height = height(&full.rows);
        let entry = tiles.entries.get_mut(&object.id).unwrap();
        let (released, _receiver) = channel::unbounded();
        let raster = image::RgbaImage::new(200, 200);
        entry.attachments.pictures.insert("chart.png".into(), Arc::new(Picture {
            image: Arc::new(RenderImage::new([image::Frame::new(raster)])),
            natural: [200, 200],
            stamp: String::new(),
            released,
        }));
        entry.attachments.version = Some(1);
        assert!(tiles.complete(0, &object.id, Ok(Ok(full)), Instant::now()));

        let content = tiles.entries[&object.id].content.as_ref().unwrap();
        assert!(height(&content.rows) >= text_height + 160, "the late text replaced the picture with its label");
    }

    #[cfg(unix)]
    #[test]
    fn four_note_attachments_share_the_hidpi_budget_and_survive_a_saved_text_edit() {
        let root = tempfile::tempdir().unwrap();
        let paths = ["wide.png", "tall.png", "square.png", "wide2.png"];
        for (path, [w, h]) in paths.into_iter().zip([[1800, 400], [720, 1800], [1100, 1100], [1600, 800]]) {
            image::RgbImage::from_pixel(w, h, image::Rgb([216, 80, 12])).save(root.path().join(path)).unwrap();
        }
        let root_path = root.path().to_str().unwrap();
        let (released, _) = channel::unbounded();
        let link = Link::Socket(root.path().join("unused.sock"));
        let markdown = paths.map(|path| format!("![Chart]({path})\n")).join("\n");
        let first = scene(&markdown, 1, 1, "one");
        let object = &first.objects[0];
        let layout = layout(640., 1100.);
        let mut tiles = NoteTiles::default();
        tiles.sync(1, 1, Some(&first));
        tiles.begin(1, first.objects.iter(), |_| true);
        tiles.prepare_at(object, layout, 2.);
        let entry = tiles.entries.get_mut(&object.id).unwrap();
        let checked = entry.content.as_ref().unwrap().paths.clone();
        let demand = entry.attachments.wanted;
        let pictures = smol::block_on(read_pictures(&link, root_path, &checked, &Pictures::new(), demand, true, &released));
        let size = |path: &str| pictures[path].image.size(0);
        assert_eq!(pictures.len(), paths.len());
        assert!(size("wide.png").width.0 >= 1200, "{:?}", size("wide.png"));
        assert!(size("tall.png").height.0 >= 1500, "{:?}", size("tall.png"));
        assert!(pictures.values().map(|picture| {
            let size = picture.image.size(0);
            size.width.0 as u32 * size.height.0 as u32
        }).sum::<u32>() <= PICTURE_PIXELS);
        entry.attachments.pictures = pictures;
        entry.attachments.checked = Some((checked, demand));

        let next = scene(&format!("# A new title\n\n{markdown}"), 1, 2, "one");
        tiles.sync(1, 2, Some(&next));
        tiles.begin(1, next.objects.iter(), |_| true);
        let (drawn, _) = tiles.prepare_at(&next.objects[0], layout, 2.);
        assert!(height(drawn.unwrap().rows) > 1000, "saved text replaced the pictures with their labels");
        let entry = &tiles.entries[&object.id];
        assert!(!entry.attachments.wants(&entry.content.as_ref().unwrap().paths));

        let long = scene(&format!("{markdown}\n{}…", "x".repeat(400 - markdown.len() - 1)), 1, 3, "one");
        assert!(long.objects[0].listed_start());
        tiles.sync(1, 3, Some(&long));
        tiles.begin(1, long.objects.iter(), |_| true);
        let (drawn, wanted) = tiles.prepare_at(&long.objects[0], layout, 2.);
        assert!(wanted && height(drawn.unwrap().rows) > 1000, "the excerpt should keep its known pictures");
    }

    #[test]
    fn exactly_400_scalars_including_ellipsis_does_not_request_full_text() {
        let board = scene(&format!("{}…", "☀".repeat(399)), 1, 1, "one");
        let mut tiles = NoteTiles::default();
        tiles.sync(1, 1, Some(&board));
        tiles.begin(board.objects.len(), board.objects.iter(), |_| true);
        assert!(!tiles.prepare(&board.objects[0], layout(190., 90.)).1);
    }

    #[test]
    fn a_note_stays_where_it_was_read_as_its_text_grows() {
        let paragraph = |i| format!("{i} the text of a paragraph that takes a few more rows once it is larger\n\n");
        let markdown: String = (0..4).map(paragraph).collect();
        let frame = Frame { x: 0., y: 0., w: 320., h: 90. };
        let [small, large] = [1., 1.6].map(|content| Layout::new(frame, 1., content).unwrap());
        let first = scene(&markdown, 1, 1, "one");
        let mut tiles = NoteTiles::default();
        tiles.sync(1, 1, Some(&first));
        tiles.begin(1, first.objects.iter(), |_| true);
        tiles.prepare(&first.objects[0], small);
        assert!(matches!(tiles.scroll("obj_000", 1, 4.), Scroll::Moved { .. }));
        let under = |tiles: &NoteTiles, y: f64, scale: f64| {
            let entry = &tiles.entries["obj_000"];
            note_markdown::place(&entry.content.as_ref().unwrap().rows, entry.offset + y / scale)
        };

        // What is under the pointer.
        let before = under(&tiles, 30., 1.);
        tiles.hold("obj_000", 30.);
        tiles.prepare(&first.objects[0], large);
        assert!((under(&tiles, 30., 1.6) - before).abs() < 1e-6);

        // The first row, and the board has it at another revision by then.
        let before = under(&tiles, 0., 1.6);
        let second = scene(&markdown, 1, 2, "one");
        tiles.sync(1, 2, Some(&second));
        tiles.begin(1, second.objects.iter(), |_| true);
        tiles.prepare(&second.objects[0], small);
        assert!((under(&tiles, 0., 1.) - before).abs() < 1e-6 && before > 0.);
    }

    #[test]
    fn a_note_keeps_what_it_quotes_as_it_is_edited_and_asks_again() {
        let fence = "```rs file=a.rs#L1\n```";
        let excerpt = |line: &str| Ok(vec![Arc::new(serde_json::from_value::<NoteExcerpt>(json!({
            "info": "rs file=a.rs#L1", "propose": false, "state": "live", "path": "a.rs", "file": "/test/a.rs",
            "range": {"start": 1, "end": 1}, "lines": [line],
        })).unwrap())]);
        let mut tiles = NoteTiles::default();
        let show = |tiles: &mut NoteTiles, markdown: &str, rev| {
            let board = scene(markdown, 1, rev, "one");
            tiles.sync(1, rev, Some(&board));
            tiles.begin(1, board.objects.iter(), |_| true);
            let rows = format!("{:?}", tiles.prepare(&board.objects[0], layout(300., 300.)).0.unwrap().rows);
            (rows, tiles.wants_quotes(&board.objects[0]))
        };
        let read = |tiles: &mut NoteTiles, result| {
            tiles.quoting += 1;
            let quoted = &mut tiles.entries.get_mut("obj_000").unwrap().quoted;
            (quoted.asked, quoted.reading, quoted.old) = (7, true, false);
            tiles.finish_quotes("obj_000", 7, result)
        };
        assert!(!show(&mut tiles, "# no code", 1).1);
        assert!(show(&mut tiles, fence, 2).1);
        assert!(read(&mut tiles, excerpt("let first;")));
        let (rows, wants) = show(&mut tiles, fence, 2);
        assert!(rows.contains("let first;") && !wants, "{rows}");
        assert_eq!(tiles.files("obj_000").collect::<Vec<_>>(), ["/test/a.rs"]);

        // The text of the note changes, so what it quotes may.
        let (rows, wants) = show(&mut tiles, &format!("More\n\n{fence}"), 3);
        assert!(rows.contains("let first;") && wants, "{rows}");
        // The same again is nothing to draw, and a host out of reach leaves what there is.
        assert!(!read(&mut tiles, excerpt("let first;")));
        assert!(!read(&mut tiles, Err(TransportError::InvalidBoard)));
        // The file changes.
        let before = tiles.version("obj_000");
        assert!(tiles.reread_quotes("obj_000") && show(&mut tiles, &format!("More\n\n{fence}"), 3).1);
        assert!(read(&mut tiles, excerpt("let second;")) && tiles.version("obj_000") != before);
        assert!(show(&mut tiles, &format!("More\n\n{fence}"), 3).0.contains("let second;"));
    }

    #[test]
    fn an_offline_note_uses_its_listed_text_without_requesting_more() {
        let markdown = format!("[jump](easl:key/target) {}…", "x".repeat(376));
        let board = scene(&markdown, 1, 1, "one");
        let note = &board.objects[0];
        assert!(note.listed_start());
        let mut tiles = NoteTiles::default();
        tiles.sync(1, 1, None);
        tiles.begin(board.objects.len(), board.objects.iter(), |_| true);
        let (preview, wanted) = tiles.prepare(note, layout(190., 90.));
        assert!(preview.unwrap().rows.len() > 1);
        assert!(!wanted, "a closed board cannot return full note text");
        assert!(matches!(tiles.scroll(&note.id, 1, 1.), Scroll::Moved { repaint: true }));
    }

    #[test]
    fn full_text_survives_pans_until_lru_eviction_without_refetching() {
        let listed = format!("{}…", "short line\n".repeat(36) + "line");
        assert_eq!(listed.chars().count(), 401);
        let board = scene(&listed, CACHE_ENTRIES + 1, 1, "one");
        let bounds = layout(190., 90.);
        let mut tiles = NoteTiles::default();
        tiles.sync(1, 1, Some(&board));
        let first = &board.objects[0];
        let rest = &board.objects[1..CACHE_ENTRIES];
        let extra = &board.objects[CACHE_ENTRIES];
        tiles.begin(board.objects.len(), board.objects.iter(), |_| true);
        assert!(tiles.prepare(first, bounds).1);
        let _send = pending(&mut tiles, &first.id);
        let full = Content::new(&"full line after the listing\n".repeat(95), bounds.width);
        assert!(tiles.complete(0, &first.id, Ok(Ok(full)), Instant::now()));
        tiles.begin(board.objects.len(), board.objects.iter(), |_| true);
        assert!(!tiles.prepare(first, bounds).1);
        assert!(matches!(tiles.scroll(&first.id, 1, 70.), Scroll::Moved { .. }));
        assert_eq!(tiles.entries[&first.id].offset, 70. * PREVIEW_LINE);

        tiles.begin(board.objects.len(), board.objects.iter(), |_| true);
        for object in rest {
            assert!(tiles.prepare(object, bounds).1);
        }
        tiles.begin(board.objects.len(), board.objects.iter(), |object| object.id != first.id);
        assert!(tiles.prepare(extra, bounds).1);
        assert!(!tiles.entries.contains_key(&first.id));
        assert!(tiles.entries.contains_key(&rest[0].id));
        assert_eq!(tiles.entries.len(), CACHE_ENTRIES);
        tiles.begin(board.objects.len(), board.objects.iter(), |object| object.id == first.id);
        assert!(tiles.prepare(first, bounds).1);
    }

    #[test]
    fn short_notes_neither_crowd_out_nor_evict_long_notes() {
        let long = format!("{}…", "short line\n".repeat(36) + "line");
        let short = "A short note.";
        let notes = (0..CACHE_ENTRIES + SHORT_ENTRIES + 3).map(|i| json!({
            "id": format!("obj_{i:03}"), "type": "note", "rev": 1, "z": i,
            "frame": {"x": 0, "y": 0, "w": 190, "h": 90},
            "props": {"markdown": if i < SHORT_ENTRIES + 1 { short } else { long.as_str() }},
        })).collect::<Vec<_>>();
        let snapshot = json!({"board": "brd_test", "root": "/test", "opening": "one", "revision": 1, "objects": notes});
        let board = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let (shorts, longs) = board.objects.split_at(SHORT_ENTRIES + 1);
        let bounds = layout(190., 90.);
        let mut tiles = NoteTiles::default();
        tiles.sync(1, 1, Some(&board));

        // More visible short notes than their bound, then a long one: it still reads.
        tiles.begin(board.objects.len(), board.objects.iter(), |_| true);
        for object in shorts {
            assert!(!tiles.prepare(object, bounds).1, "short notes never read");
        }
        assert!(tiles.prepare(&longs[0], bounds).1, "a visible long note reads past visible short ones");
        let _send = pending(&mut tiles, &longs[0].id);
        let full = Content::new(&"full line after the listing\n".repeat(95), bounds.width);
        assert!(tiles.complete(0, &longs[0].id, Ok(Ok(full)), Instant::now()));
        let count = |tiles: &NoteTiles, long| tiles.entries.values().filter(|entry| entry.long == long).count();
        assert_eq!((count(&tiles, false), count(&tiles, true)), (SHORT_ENTRIES, 1));

        // Fill the long bound with offscreen entries; short notes then cannot evict them.
        tiles.begin(board.objects.len(), board.objects.iter(), |object| longs.iter().any(|long| long.id == object.id));
        for object in &longs[1..CACHE_ENTRIES] {
            assert!(tiles.prepare(object, bounds).1);
        }
        assert_eq!(count(&tiles, true), CACHE_ENTRIES);
        tiles.begin(board.objects.len(), board.objects.iter(), |object| shorts.iter().any(|short| short.id == object.id));
        for object in shorts {
            tiles.prepare(object, bounds);
        }
        assert_eq!((count(&tiles, false), count(&tiles, true)), (SHORT_ENTRIES, CACHE_ENTRIES));
        assert!(tiles.entries[&longs[0].id].content.as_ref().unwrap().rows.len() > 40, "fetched text survives");
    }

    #[test]
    fn a_closed_worker_frees_its_slot_and_backs_off_without_waking_idle() {
        let board = scene(&format!("{}…", "x".repeat(400)), 1, 1, "one");
        let mut tiles = NoteTiles::default();
        tiles.sync(1, 1, Some(&board));
        let note = &board.objects[0];
        let bounds = layout(90., 80.);
        tiles.begin(board.objects.len(), board.objects.iter(), |_| true);
        assert!(tiles.prepare(note, bounds).1);
        let mut now = Instant::now();
        for delay in [250, 500, 1000, 2000, 4000, 4000] {
            let send = pending(&mut tiles, &note.id);
            drop(send);
            let result = smol::block_on(tiles.jobs[0].as_ref().unwrap().outcome.recv());
            assert!(!tiles.complete(0, &note.id, result, now));
            assert!(tiles.jobs[0].is_none());
            assert!(matches!(tiles.scroll(&note.id, 1, 1.), Scroll::Moved { .. }));
            now += Duration::from_millis(delay);
            let entry = tiles.entries.get_mut(&note.id).unwrap();
            assert!(!entry.request(None));
            assert!(!entry.request(Some(now - Duration::from_millis(1))));
            assert!(entry.request(Some(now)));
        }
    }

    #[test]
    fn an_old_opening_or_revision_can_neither_publish_nor_claim_scroll() {
        let markdown = format!("{}…", "x".repeat(400));
        let board = scene(&markdown, 1, 1, "one");
        let mut tiles = NoteTiles::default();
        let note = &board.objects[0];
        let bounds = layout(90., 80.);
        tiles.sync(1, 1, Some(&board));
        tiles.begin(board.objects.len(), board.objects.iter(), |_| true);
        assert!(tiles.prepare(note, bounds).1);
        let _send = pending(&mut tiles, &note.id);
        assert!(matches!(tiles.scroll(&note.id, 1, 3.), Scroll::Moved { .. }));

        let edited = scene("Short", 1, 2, "one");
        tiles.sync(1, 2, Some(&edited));
        assert_eq!(tiles.scroll(&note.id, 1, 3.), Scroll::Edge);
        let stale = Content::new(&"old text\n".repeat(70), bounds.width);
        assert!(!tiles.complete(0, &note.id, Ok(Ok(stale)), Instant::now()));
        assert!(!tiles.prepare(&edited.objects[0], bounds).1);
        assert_eq!(tiles.entries[&note.id].offset, 0.);
        assert_eq!(tiles.scroll(&note.id, 2, 3.), Scroll::Edge);

        let reopened = scene(&markdown, 1, 2, "two");
        tiles.sync(1, 3, Some(&reopened));
        assert!(tiles.prepare(&reopened.objects[0], bounds).1);
    }

    #[test]
    fn permanent_refusals_do_not_retry_and_scroll_clamps_at_each_edge() {
        let board = scene(&format!("{}…", "x".repeat(400)), 1, 1, "one");
        let mut tiles = NoteTiles::default();
        let note = &board.objects[0];
        let bounds = layout(90., 80.);
        tiles.sync(1, 1, Some(&board));
        tiles.begin(board.objects.len(), board.objects.iter(), |_| true);
        assert!(tiles.prepare(note, bounds).1);
        let _send = pending(&mut tiles, &note.id);
        let refused = PreviewError::Transport(TransportError::AmbiguousNote);
        assert!(!tiles.complete(0, &note.id, Ok(Err(refused)), Instant::now()));
        tiles.begin(board.objects.len(), board.objects.iter(), |_| true);
        assert!(!tiles.prepare(note, bounds).1);
        assert_eq!(tiles.scroll(&note.id, 1, -1.), Scroll::Edge);
        assert_eq!(tiles.scroll(&note.id, 1, 1000.), Scroll::Moved { repaint: true });
        assert_eq!(tiles.scroll(&note.id, 1, 1.), Scroll::Edge);

        let resized = layout(500., 900.);
        assert!(!tiles.prepare(note, resized).1);
        assert_eq!(tiles.entries[&note.id].offset, 0.);
        assert_eq!(tiles.scroll(&note.id, 1, 1.), Scroll::Edge);
    }

    #[test]
    fn a_tile_as_wide_as_before_keeps_its_rows_and_a_wider_one_wraps_again() {
        let source = "Some words that will fit in fewer rows when there is more room.";
        let board = scene(source, 1, 1, "one");
        let note = &board.objects[0];
        let mut tiles = NoteTiles::default();
        tiles.sync(1, 1, Some(&board));
        tiles.begin(board.objects.len(), board.objects.iter(), |_| true);
        tiles.prepare(note, layout(90., 80.));
        let rows = |tiles: &NoteTiles| {
            let content = tiles.entries[&note.id].content.as_ref().unwrap();
            (content.rows.as_ptr(), content.rows.len())
        };
        let before = rows(&tiles);
        tiles.prepare(note, layout(90., 120.));
        assert_eq!(rows(&tiles), before);
        tiles.prepare(note, layout(330., 80.));
        assert!(rows(&tiles).1 < before.1);
    }

    #[test]
    fn the_lines_of_a_note_are_read_once_while_it_is_pointed_at_and_again_when_it_changed() {
        let mut tiles = NoteTiles::default();
        let bounds = layout(300., 300.);
        let mut point = |markdown: &str, rev| {
            let board = scene(markdown, 1, rev, "one");
            let note = &board.objects[0];
            tiles.sync(1, rev, Some(&board));
            tiles.begin(1, board.objects.iter(), |_| true);
            tiles.prepare(note, bounds);
            let [first, again] = [30., 32.].map(|x| {
                let (_, lines, place) = tiles.block_at(note, bounds, [bounds.rows.x + x, bounds.rows.y + 8.]).unwrap();
                (std::ptr::from_ref(lines), place)
            });
            assert_eq!(first, again);
            first.1.block
        };
        assert_eq!(point("One", 1), NoteBlock::Paragraph);
        assert_eq!(point("# One", 2), NoteBlock::Heading);
    }

    #[test]
    fn a_late_diagram_cannot_replace_rows_after_a_resize_or_reopen() {
        let board = scene("```mermaid\ngraph TD\nA --> B\n```\nAfter", 1, 1, "one");
        let note = &board.objects[0];
        let mut tiles = NoteTiles::default();
        tiles.sync(1, 1, Some(&board));
        tiles.begin(board.objects.len(), board.objects.iter(), |_| true);
        for (serial, reopen) in [(1, false), (2, true)] {
            tiles.prepare(note, layout(300., 180.));
            assert!(tiles.wants_diagram(note, false));
            let entry = tiles.entries.get_mut(&note.id).unwrap();
            let content = entry.content.as_mut().unwrap();
            let (source, width) = content.document.diagrams(content.width).next().unwrap();
            let result = tiles.mermaid.render(source, width, Theme::Dark);
            assert!(result.is_ok());
            let rows = content.document.wrap_art(content.width, &[DiagramState::Shown(result.clone())], &entry.attachments.pictures);
            content.rendering = Some((0, serial));
            tiles.renders = 1;

            if reopen {
                let other = scene(note.preview().unwrap(), 1, 1, "two");
                tiles.sync(1, 2, Some(&other));
                tiles.begin(other.objects.len(), other.objects.iter(), |_| true);
            }
            tiles.prepare(note, layout(620., 180.));
            assert!(tiles.finish_diagram(&note.id, 0, serial, result, rows));
            assert!(tiles.wants_diagram(note, false));
        }
    }

    #[test]
    fn the_bounded_preview_footer_consumes_only_the_forward_edge_tick() {
        let board = scene(&format!("{}…", "x".repeat(400)), 1, 1, "one");
        let note = &board.objects[0];
        let bounds = layout(90., 80.);
        let mut tiles = NoteTiles::default();
        tiles.sync(1, 1, Some(&board));
        tiles.begin(board.objects.len(), board.objects.iter(), |_| true);
        assert!(tiles.prepare(note, bounds).1);
        let _send = pending(&mut tiles, &note.id);
        let oversized = PreviewError::Transport(TransportError::ReplyTooLarge);
        assert!(tiles.complete(0, &note.id, Ok(Err(oversized)), Instant::now()));
        assert!(!tiles.prepare(note, bounds).1);
        assert_eq!(tiles.scroll(&note.id, 1, 1000.), Scroll::Moved { repaint: true });
        assert_eq!(tiles.scroll(&note.id, 1, 1.), Scroll::Cap);
        assert_eq!(tiles.scroll(&note.id, 1, -1.), Scroll::Moved { repaint: true });
    }
}
