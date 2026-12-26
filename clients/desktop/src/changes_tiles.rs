//! Live diffs of changes tiles: read whole off the main thread, read again when the files or git's
//! index have changed, and drawn row by row where the tile shows them.

use super::board_picture::State;
use super::canvas_edit::Edits;
use super::changes_actions::{Action, Diff, Line, Model, Review, Scope, look, read_git};
use super::changes_rows::{self as rows, Place, Row, Rows, View};
use super::code_tiles::FONT;
use super::drawing_toolbar::Tip;
use super::icons;
use super::miniature::{Pen, Run, Small, Type, whole};
use super::scroll_bars::Bar;
use super::tile_notice::{Notice, sentence};
use super::{Availability, Viewer, ZoomText, graph_body, holds, pixels, short_line, titled};
use crate::palette::{
    ACCENT, ADDED_MARK, ADDED_SURFACE, BOARD, ERROR, FOCUS_RING, HAIRLINE, HEADER, HIGHLIGHT, INK, MUTED, OUTLINE, PANEL, RAISED,
    REMOVED_MARK, REMOVED_SURFACE, SELECTED_TEXT, corners, light, rgb, tint,
};
use crate::settings;
use easl_desktop::{
    BoardObject, ChangesRequest, CodeHost, Comparison, EditAction, Frame, Kind, Link, PreviewError, Scene, TransportError,
    changes_preview,
};
use gpui::{
    ClickEvent, Context, Div, FontWeight, HighlightStyle, MouseButton, MouseDownEvent, SharedString, Stateful, Task, TextRun,
    TextSystem, Window, div, prelude::*, px,
};
use smol::{channel::{self, Receiver, Sender}, future};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

/// The strip over the rows, which says what is compared.
const STRIP: f64 = 28.;
/// How many tiles' diffs are read at once, and how many are kept of tiles that are out of view.
const PARALLEL: usize = 2;
const KEPT: usize = 8;
/// How often the files of a tile in view are looked at. Over SSH a look is a process on both ends.
const EVERY: Duration = Duration::from_secs(2);
const EVERY_REMOTE: Duration = Duration::from_secs(4);
/// How much less often in a window that shows, but that the user is not in.
const ASIDE: u32 = 3;
/// A look never takes more than this part of the time.
const SHARE: u32 = 10;
/// A tile narrower than this has no room for its headers' buttons, nor then for the question of a
/// Discard, so it does not take the keyboard either. The filter needs more.
const BUTTONS: f64 = 240.;
const FILTERS: f64 = 400.;

/// `props.viewed`: files marked as viewed, each with what its diff was then.
pub(super) type Viewed = BTreeMap<String, String>;

fn matching_review<'a>(scene: &'a Scene, base: &str, checkout: Option<&str>) -> Option<(&'a str, Frame)> {
    let checkout = checkout.unwrap_or(&scene.root);
    scene.on_board().find_map(|object| {
        let root = object.file_root.as_deref().filter(|root| !matches!(*root, "" | ".")).unwrap_or(&scene.root);
        if object.review_base.as_deref() != Some(base)
            || root != checkout
            || object.archived()
        {
            return None;
        }
        Some((object.id.as_str(), object.drawable_frame()?))
    })
}

impl Viewer {
    pub(super) fn review_epoch(&mut self) -> Option<u64> {
        let epoch = self.edit_scene().filter(|scene| !scene.closed).map(|scene| scene.epoch);
        if epoch.is_none() {
            self.edits.notice = Some("Board editing is unavailable.".into());
        }
        epoch
    }

    pub(super) fn review_changes(&mut self, base: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.edits.busy() {
            return;
        }
        let Some(epoch) = self.review_epoch() else { return };
        let base = if base == "head" { "HEAD" } else { base };
        self.leave_tile(window, cx);
        let root = self.board_tabs.worktree().map(|worktree| worktree.path.clone());
        if let Some((id, frame)) = matching_review(self.scene.as_ref().unwrap(), base, root.as_deref()) {
            let id = id.to_owned();
            self.edits.notice = None;
            self.show_link_target_in(&id, frame, self.navigation_viewport(window));
            self.changes.refresh(&id);
            return;
        }
        let frame = self.new_tile_frame([600., 380.], window);
        let edit = self.edits.author(epoch, EditAction::CreateChanges { frame, base: base.to_owned(), root });
        self.send_edit(edit);
    }
}

#[derive(Clone, Copy)]
pub(super) struct Layout {
    /// What the tile has under its title, on screen.
    pub(super) body: Frame,
    /// The zoom that the tile is drawn at.
    zoom: f64,
    /// How large what it shows is: that, times its content zoom.
    pub(super) scale: f64,
}

impl Layout {
    pub(super) fn new(object: &BoardObject, frame: Frame, zoom: f64) -> Option<Self> {
        let (body, scale) = (graph_body(frame, zoom), zoom * object.content_zoom);
        let room = titled(frame, zoom) && holds(frame, zoom, 88., 0.) && body.h > (STRIP + rows::LINE) * scale;
        room.then_some(Self { body, zoom, scale })
    }

    /// Where the rows show.
    pub(super) fn rows(&self) -> Frame {
        let strip = STRIP * self.scale;
        Frame { y: self.body.y + strip, h: self.body.h - strip, ..self.body }
    }

    /// The tile's width, and the height that its rows have, as they are at 100%.
    fn width(&self) -> f64 {
        self.body.w / self.scale
    }

    fn page(&self) -> f64 {
        self.body.h / self.scale - STRIP
    }

    pub(super) fn has_buttons(&self) -> bool {
        self.width() >= BUTTONS
    }
}

/// Where the parts of a line are, from the left of the tile at 100%.
#[derive(Clone, Copy)]
struct Grid {
    advance: f64,
    digits: usize,
}

impl Grid {
    const LEAD: f64 = 10.;

    fn new(diff: &Diff, text: &TextSystem) -> Self {
        let font = text.resolve_font(&gpui::font(settings::mono()));
        let advance = text.advance(font, px(FONT), 'm').map_or(6.6, |size| f64::from(size.width));
        Self { advance, digits: diff.digits }
    }

    fn sign(&self) -> f64 {
        Self::LEAD + (2 * self.digits + 1) as f64 * self.advance + 8.
    }

    fn text(&self) -> f64 {
        self.sign() + self.advance + 6.
    }

    /// How much of a line fits a tile of `width`.
    fn columns(&self, width: f64) -> usize {
        ((width - self.text() - 12.) / self.advance + 1e-3).floor().max(8.) as usize
    }

    fn numbers(&self, line: &Line) -> String {
        let number = |number: usize| if number == 0 { String::new() } else { number.to_string() };
        format!("{:>width$} {:>width$}", number(line.old), number(line.new), width = self.digits)
    }
}

/// A diff as it was read, and its number among those that were.
pub(super) struct Shown {
    pub(super) number: u64,
    pub(super) model: Model,
    pub(super) diff: Diff,
}

struct Job {
    /// Cancels the read once it is dropped.
    _cancel: Receiver<()>,
    ended: Receiver<()>,
    number: u64,
}

struct Laid {
    columns: usize,
    rows: Rows,
    /// The zoom it was last drawn at, and the height that the rows then had.
    scale: f64,
    page: f64,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Reveal {
    #[default]
    No,
    /// Only as far as it is out of view.
    Whole,
    /// With the file's name at the top.
    Top,
}

#[derive(Default)]
struct Tile {
    /// What its props have it compare, and the tile's revision.
    key: u64,
    rev: u64,
    seen: u64,
    shown: Option<Arc<Shown>>,
    notice: Option<SharedString>,
    /// The files are not what they were when it was read.
    stale: bool,
    looked: Option<String>,
    /// A read failed, and may work from then on. None after it: never, as the tile is.
    retry: Option<Option<Instant>>,
    job: Option<Job>,
    view: View,
    viewed: Viewed,
    /// Files that it has listed, and those that are folded as they were viewed.
    known: HashSet<String>,
    marked: HashSet<String>,
    laid: Option<Laid>,
    offset: f64,
    /// What stays where it is while the rows change: at the top, or so far under the top of the tile.
    hold: Option<(Place, Option<f64>)>,
    /// What the keys act on: a file, and its hunk.
    current: Option<(String, usize)>,
    reveal: Reveal,
}

impl Tile {
    fn waits(&self) -> bool {
        self.job.is_none() && match self.retry {
            Some(retry) => retry.is_some_and(|at| Instant::now() >= at),
            None => self.shown.is_none() || self.stale,
        }
    }

    fn keep(&mut self) {
        if self.offset > 0. && self.hold.is_none()
            && let (Some(laid), Some(shown)) = (&self.laid, &self.shown)
        {
            self.hold = laid.rows.place(&shown.diff, self.offset).map(|place| (place, None));
        }
    }

    /// Lays out its rows as its view is now.
    fn arrange(&mut self, columns: usize, scale: f64, page: f64) {
        let Some(shown) = &self.shown else { return };
        let more = shown.model.more > 0 || shown.model.cut;
        let rows = Rows::new(&shown.diff, &self.view, columns, more);
        self.laid = Some(Laid { columns, rows, scale, page });
        self.settle();
    }

    /// Comes to where it has to be scrolled to, or as near as its rows go.
    fn settle(&mut self) {
        let (Some(shown), Some(laid)) = (&self.shown, &self.laid) else { return };
        if let Some((place, under)) = self.hold.take()
            && let Some(at) = laid.rows.locate(&shown.diff, &place)
        {
            self.offset = at - under.map_or(0., |under| under / laid.scale - STRIP);
        }
        let reveal = std::mem::take(&mut self.reveal);
        if reveal != Reveal::No
            && let Some((file, hunk)) = self.current()
            && let (Some(name), Some(row)) = (laid.rows.find(file, None), laid.rows.find(file, hunk))
        {
            // The file's name stays over a hunk that is not its first.
            let top = if hunk.is_none_or(|hunk| hunk == 0) { laid.rows.top(name) } else { laid.rows.top(row) - rows::FILE };
            let bottom = laid.rows.end(row) - laid.page;
            self.offset = if reveal == Reveal::Top || top < self.offset || bottom > top { top } else { self.offset.max(bottom) };
        }
        self.offset = self.offset.clamp(0., self.limit());
    }

    /// How far it scrolls.
    fn limit(&self) -> f64 {
        self.laid.as_ref().map_or(0., |laid| (laid.rows.height() - laid.page).max(0.))
    }

    fn lay(&mut self, layout: Layout, columns: usize) {
        let (scale, page) = (layout.scale, layout.page());
        match &mut self.laid {
            Some(laid) if laid.columns == columns => {
                (laid.scale, laid.page) = (scale, page);
                self.settle();
            }
            _ => {
                self.keep();
                self.arrange(columns, scale, page);
            }
        }
    }

    /// Changes what it leaves out, with the row at its top still there.
    fn change_view(&mut self, change: impl FnOnce(&mut View)) {
        self.keep();
        change(&mut self.view);
        if let Some(Laid { columns, scale, page, .. }) = self.laid {
            self.arrange(columns, scale, page);
        }
    }

    /// Folds the files that are deleted or viewed when they first show, those viewed since, and no
    /// longer those viewed that changed.
    fn follow_viewed(&mut self) {
        let Some(shown) = self.shown.clone() else { return };
        let (mut fold, mut unfold) = (Vec::new(), Vec::new());
        for file in &shown.diff.files {
            let viewed = self.viewed.get(&file.path) == Some(&file.print);
            let new = self.known.insert(file.path.clone());
            if viewed && self.marked.insert(file.path.clone()) || new && file.deleted {
                fold.push(file.path.clone());
            } else if !viewed && self.marked.remove(&file.path) {
                unfold.push(&file.path);
            }
        }
        if !fold.is_empty() || !unfold.is_empty() {
            self.change_view(|view| {
                view.folded.extend(fold);
                view.folded.retain(|path| !unfold.contains(&path));
            });
        }
    }

    /// The hunk now at the current one's place, or the next one if its file went.
    fn current(&self) -> Option<(usize, Option<usize>)> {
        let ((path, hunk), files) = (self.current.as_ref()?, &self.shown.as_ref()?.diff.files);
        let stops = &self.laid.as_ref()?.rows;
        stops.stops().rfind(|(file, at)| files[*file].path == *path && at.is_none_or(|at| at <= *hunk))
            .or_else(|| stops.stops().find(|(file, _)| files[*file].path > *path))
            .or_else(|| stops.stops().next_back())
    }

    fn pick(&mut self, (file, hunk): (usize, Option<usize>), reveal: Reveal) {
        if let Some(shown) = &self.shown {
            self.current = Some((shown.diff.files[file].path.clone(), hunk.unwrap_or(0)));
            self.reveal = reveal;
        }
    }
}

/// What a point of a tile's lines is over.
pub(super) struct Aim {
    pub(super) file: usize,
    pub(super) hunk: usize,
    pub(super) line: usize,
    /// The place in the line's text. None over its numbers.
    pub(super) byte: Option<usize>,
}

#[derive(Default)]
pub(super) struct ChangesTiles {
    pub(super) link: Option<Link>,
    scope: Option<(u64, u64, String)>,
    tiles: HashMap<String, Tile>,
    frame: u64,
    reads: u64,
    watch: Option<Task<()>>,
}

/// What a read asks for.
struct Ask {
    board: String,
    root: String,
    opening: String,
    id: String,
    rev: u64,
    comparison: Comparison,
}

/// Git's own answer where the viewer can run it, and else what easld gives out in parts.
async fn read(link: &Link, ask: &Ask, cancel: &Sender<()>) -> Result<(Model, Diff), PreviewError> {
    let model = match CodeHost::of(link) {
        Some(host) => read_git(&host, &Scope::new(&ask.root, &ask.comparison)).await,
        None => None,
    };
    let model = match model {
        Some(model) => model,
        None => read_pages(link, ask, cancel).await?,
    };
    let diff = Diff::new(&model, &ask.comparison, &ask.root);
    Ok((model, diff))
}

async fn read_pages(link: &Link, ask: &Ask, cancel: &Sender<()>) -> Result<Model, PreviewError> {
    let (mut raw, mut top, mut start, mut total) = (String::new(), String::new(), 1, None);
    loop {
        let request = ChangesRequest { board: &ask.board, opening: &ask.opening, id: &ask.id, rev: ask.rev, start: Some(start) };
        let page = changes_preview(link, request, cancel.closed()).await?;
        if total.replace(page.total).is_some_and(|total| total != page.total) {
            return Err(PreviewError::Invalid("the files changed while they were read"));
        }
        for line in &page.lines {
            raw.push_str(line);
            raw.push('\n');
        }
        if let Some(files) = &page.changes {
            files.worktree().clone_into(&mut top);
        }
        start = page.start + page.lines.len();
        if page.lines.is_empty() || start > page.total {
            return Ok(Model::of_host(raw.into_bytes(), top, page.truncated, &ask.comparison));
        }
    }
}

/// What the tile says of an error that lasts for as long as its props are what they are.
fn lasting(error: &PreviewError) -> Option<Option<SharedString>> {
    let PreviewError::Transport(TransportError::Server { code, message }) = error else { return None };
    // An older host does not know the method, and the tile shows its props alone.
    let unknown = matches!(code.as_str(), "unknown_method" | "unsupported") || message.starts_with("unknown method");
    match code.as_str() {
        _ if unknown => Some(None),
        "not_found" | "refused" | "invalid_params" => Some(Some(short_line(message).into())),
        _ => None,
    }
}

impl ChangesTiles {
    pub(super) fn idle(&self) -> bool {
        self.tiles.values().all(|tile| tile.job.is_none())
    }

    pub(super) fn sync(&mut self, scope: Option<(u64, u64)>, scene: Option<&Scene>) {
        let scope = scope.zip(scene.and_then(|scene| scene.opening.clone())).map(|((link, epoch), opening)| (link, epoch, opening));
        if self.scope != scope {
            self.scope = scope;
            self.tiles.clear();
        } else if let Some(scene) = scene.filter(|_| !self.tiles.is_empty()) {
            self.tiles.retain(|id, tile| {
                let Some(object) = scene.object(id).filter(|object| object.kind == Kind::Changes) else { return false };
                let key = object.code_source.unwrap_or_default();
                if std::mem::replace(&mut tile.key, key) != key {
                    tile.job = None;
                }
                if std::mem::replace(&mut tile.rev, object.rev) != object.rev {
                    (tile.stale, tile.retry) = (true, None);
                }
                true
            });
        }
    }

    pub(super) fn begin(&mut self) {
        self.frame += 1;
    }

    /// The tile `id` is in view, though this frame does not draw it.
    pub(super) fn keep(&mut self, id: &str) {
        if let Some(entry) = self.tiles.get_mut(id) {
            entry.seen = self.frame;
        }
    }

    pub(super) fn pause(&mut self) {
        for tile in self.tiles.values_mut() {
            tile.job = None;
        }
    }

    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        let ended: Vec<_> = self.tiles.values_mut().filter_map(|tile| Some(tile.job.take()?.ended)).collect();
        async move {
            for ended in ended {
                let _ = ended.recv().await;
            }
        }
    }

    /// Whether the diff of `object` has to be read, as it is not or no longer the one that shows.
    pub(super) fn wants(&self, object: &BoardObject) -> bool {
        self.scope.is_some() && self.tiles.get(&object.id).is_none_or(Tile::waits)
    }

    /// Why the tile `id` shows no diff.
    pub(super) fn notice(&self, id: &str) -> Option<Notice> {
        let tile = self.tiles.get(id).filter(|tile| tile.shown.is_none())?;
        Some(Notice::broken("Changes cannot be read").about(Some(sentence(tile.notice.as_ref()?))).retry())
    }

    /// Whether the diff of the tile `id` is on its way.
    pub(super) fn waits(&self, id: &str) -> bool {
        self.scope.is_some() && self.tiles.get(id).is_none_or(|tile| tile.job.is_some() || tile.waits())
    }

    /// Reads the diff of `object`, unless enough are being read.
    pub(super) fn start(&mut self, scene: &Scene, object: &BoardObject, window: &mut Window, cx: &mut Context<Viewer>) -> bool {
        if self.tiles.values().filter(|tile| tile.job.is_some()).count() >= PARALLEL {
            return false;
        }
        let (Some(link), Some(opening), Some(comparison)) = (self.link.clone(), scene.opening.clone(), object.comparison.as_deref()) else {
            return true;
        };
        self.reads += 1;
        let (number, id) = (self.reads, object.id.clone());
        let (canceled, cancel) = channel::bounded::<()>(1);
        let (end, ended) = channel::bounded(1);
        let tile = self.tiles.entry(id.clone()).or_default();
        (tile.key, tile.rev) = (object.code_source.unwrap_or_default(), object.rev);
        tile.seen = self.frame;
        tile.stale = false;
        tile.job = Some(Job { _cancel: cancel, ended, number });
        let ask = Ask {
            board: scene.board.clone(), root: scene.root.clone(), opening, id: id.clone(), rev: object.rev,
            comparison: comparison.clone(),
        };
        let work = cx.background_executor().spawn(async move {
            let _end: Sender<()> = end;
            let canceled = &canceled;
            future::or(async { Some(read(&link, &ask, canceled).await) }, async {
                canceled.closed().await;
                None
            }).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let Some(result) = work.await else { return };
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.sync_previews(window);
                if viewer.changes.complete(&id, number, result) && viewer.edits.shows_changes(&id) {
                    viewer.review.redrawn = true;
                }
                // Tiles whose turn waits for this one read next.
                cx.notify();
            });
        })
        .detach();
        self.forget_old();
        true
    }

    fn forget_old(&mut self) {
        let mut seen: Vec<_> = self.tiles.values().filter(|tile| tile.shown.is_some() && tile.job.is_none()).map(|tile| tile.seen).collect();
        if seen.len() > KEPT {
            seen.sort_unstable();
            let oldest = seen[seen.len() - KEPT].min(self.frame);
            for tile in self.tiles.values_mut().filter(|tile| tile.seen < oldest && tile.job.is_none()) {
                tile.keep();
                (tile.shown, tile.laid) = (None, None);
            }
        }
    }

    /// Takes what the read `number` of a tile found, if that is still its read.
    fn complete(&mut self, id: &str, number: u64, result: Result<(Model, Diff), PreviewError>) -> bool {
        let Some(tile) = self.tiles.get_mut(id).filter(|tile| tile.job.as_ref().is_some_and(|job| job.number == number)) else { return false };
        tile.job = None;
        match result {
            Ok((model, diff)) => {
                (tile.retry, tile.notice) = (None, None);
                if !model.looked.is_empty() {
                    tile.looked = Some(model.looked.clone());
                }
                if tile.shown.as_ref().is_none_or(|shown| shown.model.digest != model.digest) {
                    tile.keep();
                    tile.shown = Some(Arc::new(Shown { number, model, diff }));
                    if let Some(Laid { columns, scale, page, .. }) = tile.laid {
                        tile.arrange(columns, scale, page);
                    }
                    tile.follow_viewed();
                }
            }
            Err(error) => {
                let lasting = lasting(&error);
                tile.retry = Some(lasting.is_none().then(|| Instant::now() + EVERY));
                if let Some(notice) = lasting {
                    (tile.shown, tile.laid, tile.notice) = (None, None, notice);
                }
            }
        }
        true
    }

    /// Takes a look at the files of a tile, and says whether they have changed since they were read.
    fn look(&mut self, id: &str, looked: String) -> bool {
        let Some(tile) = self.tiles.get_mut(id) else { return false };
        if tile.looked.as_ref() == Some(&looked) {
            return false;
        }
        tile.looked = Some(looked);
        (tile.stale, tile.retry) = (true, None);
        true
    }

    /// Reads the tile again, and shows what it has until then.
    pub(super) fn refresh(&mut self, id: &str) {
        if let Some(tile) = self.tiles.get_mut(id) {
            (tile.stale, tile.retry, tile.job) = (true, None, None);
        }
    }

    /// Reads again every tile of the worktree `top`, and brings the current hunk of `id` into view.
    pub(super) fn refresh_worktree(&mut self, top: &str, id: &str) {
        for (other, tile) in &mut self.tiles {
            if other == id {
                tile.reveal = Reveal::Whole;
            } else if tile.shown.as_ref().is_none_or(|shown| shown.model.top != top) {
                continue;
            }
            (tile.stale, tile.retry, tile.job) = (true, None, None);
        }
    }

    /// What the picture of a tile that is too small to read was drawn from.
    pub(super) fn version(&self, id: &str) -> Option<u64> {
        Some(self.tiles.get(id)?.shown.as_ref()?.number)
    }

    pub(super) fn shown(&self, id: &str) -> Option<&Arc<Shown>> {
        self.tiles.get(id)?.shown.as_ref()
    }

    pub(super) fn can_scroll(&self, id: &str, delta: f64) -> bool {
        self.tiles.get(id).is_some_and(|tile| if delta < 0. { tile.offset > 0. } else { tile.offset < tile.limit() })
    }

    /// Scrolls by `delta` rows of 16 px on screen.
    pub(super) fn scroll(&mut self, id: &str, delta: f64) -> bool {
        let Some(tile) = self.tiles.get_mut(id) else { return false };
        let Some(laid) = &tile.laid else { return false };
        let to = (tile.offset + delta * rows::LINE / laid.scale).clamp(0., tile.limit());
        std::mem::replace(&mut tile.offset, to) != to
    }

    pub(super) fn bar(&self, id: &str, layout: Layout) -> Option<Bar> {
        let tile = self.tiles.get(id)?;
        let laid = tile.laid.as_ref()?;
        let thumb = thumb(laid.rows.height(), laid.page, tile.offset)?;
        Some(Bar::right_of(layout.rows(), layout.zoom, [thumb.0, thumb.1].map(|at| at * layout.scale), tile.limit() * laid.scale / rows::LINE))
    }

    /// How far it is scrolled, at 100%.
    pub(super) fn offset(&self, id: &str) -> Option<f64> {
        Some(self.tiles.get(id)?.offset)
    }

    pub(super) fn scroll_to(&mut self, id: &str, offset: Option<f64>) {
        if let Some(tile) = self.tiles.get_mut(id) {
            tile.offset = offset.unwrap_or_default().min(tile.limit());
        }
    }

    /// What a picture shows of the tile, and how high all of it is at 100%.
    pub(super) fn pictured(&self, id: &str) -> (State, Option<f64>) {
        let Some(tile) = self.tiles.get(id) else { return (State::LATE, None) };
        let state = match (&tile.shown, &tile.notice) {
            (Some(_), _) => State::Rendered,
            (None, Some(notice)) => State::Failed(notice.clone()),
            (None, None) => State::LATE,
        };
        (state, tile.laid.as_ref().map(|laid| STRIP + laid.page + tile.limit()))
    }

    /// Its content gets another size, and what is `under` px below the top of its body stays there.
    pub(super) fn hold(&mut self, id: &str, under: f64) {
        if let Some(tile) = self.tiles.get_mut(id)
            && let (Some(laid), Some(shown)) = (&tile.laid, &tile.shown)
        {
            let y = tile.offset + (under / laid.scale - STRIP).clamp(0., laid.page);
            tile.hold = laid.rows.place(&shown.diff, y).map(|place| (place, Some(under)));
        }
    }

    /// The line at `at`, or with `near` the one of the hunk `near` that is nearest to it.
    pub(super) fn aim(
        &self, id: &str, layout: Layout, at: [f64; 2], near: Option<(usize, usize)>, window: &Window,
    ) -> Option<Aim> {
        let tile = self.tiles.get(id)?;
        let (shown, laid) = (tile.shown.as_ref()?, tile.laid.as_ref()?);
        let area = layout.rows();
        let grid = Grid::new(&shown.diff, window.text_system());
        let y = (at[1] - area.y) / layout.scale;
        if near.is_none() && (!area.contains(at) || laid.rows.pinned(tile.offset).is_some_and(|(_, up)| y < rows::FILE + up)) {
            return None;
        }
        let (row, y) = laid.rows.aimed(&shown.diff, y + tile.offset, near)?;
        let Row::Line(file, hunk, line) = laid.rows.row(row) else { return None };
        let x = (at[0] - area.x) / layout.scale;
        let text = &shown.diff.files[file].hunks[hunk].lines[line].text;
        let (starts, indent) = laid.rows.wrapped(row);
        let part = ((y - laid.rows.top(row)) / rows::LINE) as usize;
        let start = part.checked_sub(1).map_or(0, |before| starts[before]);
        let end = starts.get(part).copied().unwrap_or(text.len());
        let left = grid.text() + if part == 0 { 0. } else { indent as f64 * grid.advance };
        let byte = (near.is_some() || x >= grid.text() - 3.).then(|| {
            let text = SharedString::from(text[start..end].to_owned());
            let run = TextRun { len: text.len(), font: gpui::font(settings::mono()), ..TextRun::default() };
            start + window.text_system().shape_line(text, px(FONT), &[run], None).closest_index_for_x(pixels(x - left))
        });
        Some(Aim { file, hunk, line, byte })
    }

    /// The hunk at `at` on screen, and its line there unless that is its head.
    pub(super) fn hunk_at(&self, id: &str, layout: Layout, at: [f64; 2]) -> Option<((usize, usize), Option<usize>)> {
        let tile = self.tiles.get(id)?;
        let (rows, area) = (&tile.laid.as_ref()?.rows, layout.rows());
        let y = (at[1] - area.y) / layout.scale;
        if !area.contains(at) || rows.pinned(tile.offset).is_some_and(|(_, up)| y < rows::FILE + up) {
            return None;
        }
        match rows.row(rows.at(y + tile.offset)?) {
            Row::Line(file, hunk, line) => Some(((file, hunk), Some(line))),
            Row::Hunk(file, hunk) => Some(((file, hunk), None)),
            _ => None,
        }
    }

    /// Where on screen a hunk shows, or with `line` that line of it.
    pub(super) fn hunk_area(&self, id: &str, layout: Layout, (file, hunk): (usize, usize), line: Option<usize>) -> Option<Frame> {
        let tile = self.tiles.get(id)?;
        let (rows, area) = (&tile.laid.as_ref()?.rows, layout.rows());
        let head = rows.find(file, Some(hunk))?;
        let (top, bottom) = line.map_or_else(|| (rows.top(head), rows.end(head)), |line| (rows.top(head + 1 + line), rows.top(head + 2 + line)));
        let shown = rows.pinned(tile.offset).map_or(0., |(_, up)| rows::FILE + up);
        let on_screen = |y: f64| area.y + ((y - tile.offset).max(shown) * layout.scale).min(area.h);
        let (top, bottom) = (on_screen(top), on_screen(bottom));
        (top < bottom).then_some(Frame { y: top, h: bottom - top, ..area })
    }

    /// The branch that others go into, in the repository of `id`.
    pub(super) fn default_branch(&self, id: &str) -> Option<&str> {
        self.shown(id).map(|shown| shown.model.default_branch.as_str()).filter(|name| !name.is_empty())
    }

    /// Scrolls until a line of a hunk is in view.
    pub(super) fn show_line(&mut self, id: &str, (file, hunk): (usize, usize), line: usize) {
        let Some(tile) = self.tiles.get_mut(id) else { return };
        let Some(laid) = &tile.laid else { return };
        let Some(row) = laid.rows.find(file, Some(hunk)).map(|row| row + 1 + line) else { return };
        // The file's name is over the rows.
        let (top, bottom) = (laid.rows.top(row) - rows::FILE, laid.rows.top(row + 1) - laid.page);
        tile.offset = tile.offset.max(bottom).min(top).clamp(0., tile.limit());
    }

    /// Whether the header of a file or its hunk is in view.
    pub(super) fn sees(&self, id: &str, file: usize, hunk: Option<usize>) -> bool {
        self.tiles.get(id).and_then(|tile| tile.laid.as_ref().map(|laid| (tile, laid))).is_some_and(|(tile, laid)| {
            let pinned = hunk.is_none() && laid.rows.pinned(tile.offset).is_some_and(|(pinned, _)| pinned == file);
            pinned || laid.rows.find(file, hunk).is_some_and(|row| {
                (tile.offset..tile.offset + laid.page).contains(&(laid.rows.top(row) + rows::FILE / 2.))
            })
        })
    }

    pub(super) fn current(&self, id: &str) -> Option<(usize, Option<usize>)> {
        self.tiles.get(id)?.current()
    }

    pub(super) fn pick(&mut self, id: &str, at: (usize, Option<usize>), reveal: Reveal) {
        if let Some(tile) = self.tiles.get_mut(id) {
            tile.pick(at, reveal);
        }
    }

    /// Picks the first hunk in view, or else the first of all, if none is.
    pub(super) fn pick_first(&mut self, id: &str) {
        let Some(tile) = self.tiles.get_mut(id).filter(|tile| tile.current.is_none()) else { return };
        let Some(laid) = &tile.laid else { return };
        let page = tile.offset..tile.offset + laid.page;
        let seen = |&(file, hunk): &(usize, Option<usize>)| laid.rows.find(file, hunk).is_some_and(|row| page.contains(&laid.rows.top(row)));
        let first = laid.rows.stops().find(seen).or_else(|| laid.rows.stops().next());
        if let Some(first) = first {
            tile.pick(first, Reveal::Whole);
        }
    }

    /// Goes to the next hunk or, with `files`, to the next file, or to the one before.
    pub(super) fn step(&mut self, id: &str, forward: bool, files: bool) {
        let Some(tile) = self.tiles.get_mut(id) else { return };
        let current = tile.current();
        let Some(laid) = &tile.laid else { return };
        let mut stops = laid.rows.stops().filter(|(_, hunk)| !files || hunk.is_none_or(|hunk| hunk == 0));
        let next = match current {
            None => stops.next(),
            Some(at) if forward => stops.find(|&stop| if files { stop.0 > at.0 } else { stop > at }),
            Some(at) => stops.rfind(|&stop| if files { stop.0 < at.0 } else { stop < at }),
        };
        drop(stops);
        if let Some(next) = next.or(current) {
            tile.pick(next, if files { Reveal::Top } else { Reveal::Whole });
        }
    }

    pub(super) fn is_folded(&self, id: &str, file: usize) -> bool {
        self.tiles.get(id).is_some_and(|tile| {
            tile.shown.as_ref().is_some_and(|shown| tile.view.folded.contains(&shown.diff.files[file].path))
        })
    }

    pub(super) fn fold(&mut self, id: &str, file: usize, fold: bool) {
        let Some(tile) = self.tiles.get_mut(id) else { return };
        let Some(shown) = tile.shown.clone() else { return };
        let path = &shown.diff.files[file].path;
        tile.change_view(|view| {
            let _ = if fold { view.folded.insert(path.clone()) } else { view.folded.remove(path) };
        });
    }

    /// Shows or hides the list of files, which is at the top.
    fn toggle_list(&mut self, id: &str) {
        if let Some(tile) = self.tiles.get_mut(id) {
            let show = tile.view.unlisted || tile.offset > 0.;
            tile.change_view(|view| view.unlisted = !show);
            if show {
                tile.offset = 0.;
            }
        }
    }

    pub(super) fn filter(&self, id: &str) -> &str {
        self.tiles.get(id).map_or("", |tile| &tile.view.filter)
    }

    pub(super) fn set_filter(&mut self, id: &str, filter: String) {
        if let Some(tile) = self.tiles.get_mut(id) {
            tile.change_view(|view| view.filter = filter);
            tile.offset = 0.;
        }
    }

    /// Marks `file` as viewed or no longer. The `props.viewed` with that, without the marks of files
    /// that changed since, and whether it is viewed now.
    pub(super) fn toggle_viewed(&mut self, id: &str, file: usize) -> Option<(Viewed, bool)> {
        let tile = self.tiles.get_mut(id)?;
        let shown = tile.shown.clone()?;
        let files = &shown.diff.files;
        let is_viewed = |at: usize| tile.viewed.get(&files[at].path) == Some(&files[at].print);
        let now = !is_viewed(file);
        let viewed: Viewed = (0..files.len()).filter(|&at| if at == file { now } else { is_viewed(at) })
            .map(|at| (files[at].path.clone(), files[at].print.clone()))
            .collect();
        tile.viewed.clone_from(&viewed);
        tile.follow_viewed();
        Some((viewed, now))
    }
}

impl Shown {
    /// Where it has a file or hunk that the tile showed before as `at` of `seen`, if it still does.
    pub(super) fn place(&self, seen: &Self, at: (usize, Option<usize>)) -> Option<(usize, Option<usize>)> {
        if self.number == seen.number { Some(at) } else { self.model.find(&seen.model, at) }
    }

    /// Where a line is in the working tree, or the first that a hunk changes: the file from the
    /// repository's top folder, and the number. A removed line was before the one that is there now.
    pub(super) fn target(&self, file: usize, hunk: usize, line: Option<usize>) -> Option<(String, usize)> {
        let found = &self.diff.files[file];
        if found.deleted {
            return None;
        }
        let lines = &found.hunks[hunk].lines;
        let line = line.or_else(|| lines.iter().position(|line| line.mark != b' '))?;
        let last = lines.iter().map(|line| line.new).max().unwrap_or(0);
        let number = lines[line..].iter().map(|line| line.new).find(|&new| new != 0).unwrap_or(last);
        Some((self.model.files[file].path().to_owned(), number.max(1)))
    }
}

impl ChangesTiles {
    /// The user is back in the window: the next frame looks again, if one that shows a tile did before.
    pub(super) fn look_now(&mut self) -> bool {
        self.watch.take().is_some()
    }

    /// A changes tile is in view: its files are looked at while the window shows.
    pub(super) fn watch(&mut self, window: &Window, cx: &Context<Viewer>) {
        if self.watch.is_some() || !window.is_visible() {
            return;
        }
        self.watch = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok((Some((host, tiles)), active)) = this.update_in(cx, |viewer, window, _| {
                    let watched = viewer.watched_changes(window);
                    if watched.is_none() {
                        viewer.changes.watch = None;
                    }
                    (watched, window.is_window_active())
                }) else { return };
                let began = Instant::now();
                for (id, scope) in tiles {
                    if let Some(looked) = look(&host, &scope).await {
                        let _ = this.update(cx, |viewer, cx| {
                            // An action under way reads the tile again itself.
                            if !viewer.edits.reviewing() && viewer.changes.look(&id, looked) {
                                cx.notify();
                            }
                        });
                    }
                }
                let every = if host.here() { EVERY } else { EVERY_REMOTE } * if active { 1 } else { ASIDE };
                cx.background_executor().timer(every.max(began.elapsed() * SHARE)).await;
            }
        }));
    }
}

impl Viewer {
    fn watched_changes(&self, window: &Window) -> Option<(CodeHost, Vec<(String, Scope)>)> {
        if !window.is_visible() || !matches!(self.availability, Availability::Live) {
            return None;
        }
        let scene = self.scene.as_ref().filter(|scene| !scene.closed)?;
        let host = CodeHost::of(self.changes.link.as_ref()?)?;
        let tiles: Vec<_> = self.changes.tiles.iter()
            .filter(|(_, tile)| tile.seen == self.changes.frame && tile.job.is_none())
            .filter_map(|(id, _)| Some((id.clone(), Scope::new(&scene.root, scene.object(id)?.comparison.as_deref()?))))
            .collect();
        (!tiles.is_empty()).then_some((host, tiles))
    }
}

/// What a changes tile shows beside its diff.
#[derive(Clone, Copy)]
pub(super) struct Look<'a> {
    pub(super) review: &'a Review,
    /// The tile has the keyboard.
    pub(super) keys: bool,
    pub(super) edits: &'a Edits,
    /// The marks of an edit that the host has yet to take.
    pub(super) viewed: Option<&'a Viewed>,
}

impl ChangesTiles {
    pub(super) fn paint(
        &mut self, object: &BoardObject, layout: Layout, look: Look<'_>, window: &Window, cx: &Context<Viewer>,
    ) -> Option<Div> {
        let tile = self.tiles.get_mut(&object.id)?;
        tile.seen = self.frame;
        let shown = tile.shown.clone()?;
        let viewed = look.viewed.or(object.comparison.as_deref().map(|comparison| &comparison.viewed));
        if let Some(viewed) = viewed.filter(|viewed| **viewed != tile.viewed) {
            tile.viewed = viewed.clone();
            tile.follow_viewed();
        }
        let grid = Grid::new(&shown.diff, window.text_system());
        tile.lay(layout, grid.columns(layout.width()));
        let source = SharedString::from(object.id.clone());
        let busy = look.edits.changing(&object.id, &shown).collect();
        let asked = look.review.asks(&object.id, &shown);
        Some(Painter { tile, shown: &shown, layout, grid, look, busy, asked, source, cx }.paint())
    }
}

struct Painter<'a> {
    tile: &'a Tile,
    shown: &'a Arc<Shown>,
    layout: Layout,
    grid: Grid,
    look: Look<'a>,
    /// The files and hunks that git changes or is yet to, and how.
    busy: Vec<((usize, Option<usize>), Action)>,
    /// The one whose Discard waits for a yes.
    asked: Option<(usize, Option<usize>)>,
    source: SharedString,
    cx: &'a Context<'a, Viewer>,
}

impl Painter<'_> {
    /// A length of the tile at 100%, on screen.
    fn px(&self, length: f64) -> gpui::Pixels {
        pixels(length * self.layout.scale)
    }

    /// The corner of something small that is `corner` with the theme's own corners.
    fn corner(&self, corner: f64) -> gpui::Pixels {
        self.px(corner * f64::from(corners()) / 8.)
    }

    fn text(&self, text: impl Into<SharedString>) -> ZoomText {
        ZoomText::new(text, self.layout.scale as f32)
    }

    fn id(&self, part: impl std::fmt::Display) -> SharedString {
        format!("{} {part}", self.source).into()
    }

    fn pressed(
        &self, item: Stateful<Div>, act: impl Fn(&mut Viewer, &str, &mut Window, &mut Context<Viewer>) + 'static,
    ) -> Stateful<Div> {
        let (press, click) = (self.source.clone(), self.source.clone());
        item.on_mouse_down(MouseButton::Left, self.cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
            if !event.modifiers.shift && viewer.content_hit(&press, event.position, window) {
                cx.stop_propagation();
            }
        }))
        .on_click(self.cx.listener(move |viewer, event: &ClickEvent, window, cx| {
            if let ClickEvent::Mouse(event) = event
                && !event.down.modifiers.shift
                && viewer.content_hit(&click, event.down.position, window)
                && viewer.content_hit(&click, event.up.position, window)
            {
                cx.stop_propagation();
                act(viewer, &click, window, cx);
            }
        }))
    }

    fn paint(&self) -> Div {
        let area = self.layout.rows();
        let laid = self.tile.laid.as_ref().unwrap();
        let offset = self.tile.offset;
        let mut rows = div().absolute().left_0().w_full().top(self.px(STRIP)).h(pixels(area.h)).overflow_hidden();
        if laid.rows.is_empty() {
            let why = if self.shown.diff.files.is_empty() { "No changes" } else { "No files match" };
            rows = rows.child(div().size_full().flex().items_center().justify_center().text_size(self.px(13.)).text_color(rgb(MUTED))
                .child(self.text(why)));
        }
        let current = self.look.keys.then(|| self.tile.current()).flatten();
        for at in laid.rows.visible(offset, offset + laid.page) {
            let (top, height) = (laid.rows.top(at) - offset, laid.rows.top(at + 1) - laid.rows.top(at));
            let is_current = |file, hunk| current == Some((file, Some(hunk)));
            let surface = match laid.rows.row(at) {
                Row::File(_) => Some(rgb(HEADER)),
                Row::Hunk(file, hunk) if is_current(file, hunk) => Some(tint(ACCENT, 0x24)),
                Row::Hunk(..) => Some(tint(INK, 0x0a)),
                Row::Line(file, hunk, line) => match self.shown.diff.files[file].hunks[hunk].lines[line].mark {
                    b'+' => Some(rgb(ADDED_SURFACE)),
                    b'-' => Some(rgb(REMOVED_SURFACE)),
                    _ => None,
                },
                Row::Listed(_) | Row::Notice(_) | Row::More => None,
            };
            let place = div().relative().w_full().h(self.px(height));
            let row = match laid.rows.row(at) {
                Row::Listed(file) => self.listed(place, file).into_any_element(),
                Row::File(file) => self.file(place, file, current, at).into_any_element(),
                Row::Notice(file) => place.flex().items_center().pl(self.px(Grid::LEAD + 20.)).text_color(rgb(MUTED))
                    .child(self.text(self.shown.diff.files[file].notice.unwrap_or_default())).into_any_element(),
                Row::Hunk(file, hunk) => self.hunk(place, (file, hunk), is_current(file, hunk)).into_any_element(),
                Row::Line(file, hunk, line) => self.line(place, at, (file, hunk, line), is_current(file, hunk)).into_any_element(),
                Row::More => place.flex().items_center().pl(self.px(Grid::LEAD)).text_color(rgb(MUTED))
                    .child(self.text(left_out(&self.shown.model))).into_any_element(),
            };
            // What reaches the tile's end follows its corners.
            let ends = top + height >= laid.page;
            rows = rows.child(div().absolute().left_0().w_full().top(self.px(top)).h(self.px(height.min(laid.page - top))).overflow_hidden()
                .when_some(surface, |row, surface| row.bg(surface)).when(ends, |row| row.rounded_b(pixels(self.layout.zoom * f64::from(corners()))))
                .child(row));
        }
        if let Some((file, up)) = laid.rows.pinned(offset) {
            let place = div().absolute().left_0().w_full().top(self.px(up)).h(self.px(rows::FILE)).bg(rgb(HEADER));
            rows = rows.child(self.file(place, file, current, usize::MAX)
                .child(div().absolute().bottom_0().left_0().w_full().h(px(1.)).bg(rgb(HAIRLINE))));
        }
        if let Some((top, height)) = thumb(laid.rows.height(), laid.page, offset) {
            rows = rows.child(div().absolute().right(pixels(2. * self.layout.zoom)).top(self.px(top)).h(self.px(height))
                .w(pixels(3. * self.layout.zoom)).rounded(pixels(1.5 * self.layout.zoom)).bg(rgb(OUTLINE)));
        }
        div().absolute().left(px(1.)).right(px(1.)).top(pixels(self.layout.body.y - self.top())).h(pixels(self.layout.body.h))
            .text_size(self.px(11.5)).line_height(self.px(16.)).text_color(rgb(INK))
            .child(self.strip())
            .child(rows)
    }

    /// Where the tile begins on screen.
    fn top(&self) -> f64 {
        self.layout.body.y - 1. - super::TILE_HEADER * self.layout.zoom
    }

    fn counts(&self, added: usize, removed: usize) -> Div {
        div().flex_none().flex().gap(self.px(5.)).text_size(self.px(11.))
            .when(added > 0, |counts| counts.child(div().text_color(rgb(ADDED_MARK)).child(self.text(format!("+{added}")))))
            .when(removed > 0, |counts| counts.child(div().text_color(rgb(REMOVED_MARK)).child(self.text(format!("−{removed}")))))
    }

    fn strip(&self) -> Div {
        let diff = &self.shown.diff;
        let count = diff.files.len() + self.shown.model.more;
        let listed = diff.files.len() > 1;
        let quiet = |text: String| div().flex_none().text_color(rgb(MUTED)).child(self.text(text));
        let button = |part: &str| {
            div().id(self.id(part)).h(self.px(20.)).px(self.px(5.)).flex().items_center().gap(self.px(3.)).rounded(self.corner(5.))
                .cursor_pointer().hover(|button| button.bg(rgb(HIGHLIGHT))).active(|button| button.opacity(0.7))
        };
        let base = self.pressed(button("base").min_w_0(), |viewer, id, window, cx| viewer.choose_base(id, window, cx))
            .tooltip(self.tip("Compare with   B"))
            .child(div().min_w_0().truncate().child(self.text(diff.title.clone())))
            .when(diff.uncommitted && self.layout.width() >= FILTERS, |base| base.child(quiet("vs HEAD".into())))
            .child(icons::DOWN.draw(self.px(12.), MUTED));
        let files = quiet(if count == 1 { "1 file".into() } else { format!("{count} files") });
        let files = if listed {
            let icon = if self.tile.view.unlisted { icons::RIGHT } else { icons::DOWN };
            self.pressed(button("list").flex_none(), |viewer, id, _, cx| {
                viewer.changes.toggle_list(id);
                cx.notify();
            }).child(files).child(icon.draw(self.px(12.), MUTED)).into_any_element()
        } else {
            files.into_any_element()
        };
        let viewed = diff.files.iter().filter(|file| self.tile.viewed.get(&file.path) == Some(&file.print)).count();
        let filtering = self.look.keys && self.look.review.filtering();
        let room = self.layout.width() >= FILTERS && listed;
        div().absolute().top_0().left_0().w_full().h(self.px(STRIP)).pl(self.px(Grid::LEAD - 5.)).pr(self.px(Grid::LEAD))
            .flex().items_center().gap(self.px(6.)).border_b_1().border_color(rgb(HAIRLINE))
            .child(base)
            .when(count > 0, |strip| strip.child(files).child(self.counts(diff.added, diff.removed)))
            .when(viewed > 0, |strip| strip.child(quiet(format!("{viewed} viewed"))))
            .child(div().flex_1())
            .when(room || filtering, |strip| strip.child(self.filter(filtering)))
    }

    fn filter(&self, typing: bool) -> Stateful<Div> {
        let filter = &self.tile.view.filter;
        let field = div().id(self.id("filter")).flex_none().w(self.px(150.)).h(self.px(20.)).px(self.px(7.)).flex().items_center()
            .overflow_hidden().rounded(self.corner(5.)).border_1().bg(rgb(PANEL)).cursor_text()
            .border_color(rgb(if typing { FOCUS_RING } else { HAIRLINE }))
            .hover(|field| field.border_color(rgb(FOCUS_RING)))
            .text_size(self.px(11.));
        let shown = match (typing, filter.is_empty()) {
            (true, _) => format!("{filter}▏"),
            (false, true) => "Filter files".into(),
            (false, false) => filter.clone(),
        };
        self.pressed(field, |viewer, id, window, cx| viewer.filter_changes(id, window, cx))
            .text_color(rgb(if filter.is_empty() && !typing { MUTED } else { INK }))
            .child(div().min_w_0().whitespace_nowrap().child(self.text(shown)))
    }

    fn letter(&self, file: usize) -> Div {
        let (letter, color) = self.shown.diff.files[file].letter;
        div().flex_none().w(self.px(12.)).font_family(settings::mono()).text_size(self.px(11.)).text_color(rgb(color))
            .font_weight(FontWeight::MEDIUM).child(self.text(letter))
    }

    /// A file's name, which stays whole while its folders are cut.
    fn name(&self, file: usize, color: u32) -> Div {
        let name = &self.shown.diff.files[file].name;
        let (folder, own) = name.rsplit_once('/').map_or(("", &**name), |(folder, _)| name.split_at(folder.len() + 1));
        div().min_w_0().flex().overflow_hidden().whitespace_nowrap()
            .when(!folder.is_empty(), |name| {
                name.child(div().min_w_0().truncate().text_color(rgb(MUTED)).child(self.text(folder.to_owned())))
            })
            .child(div().flex_none().text_color(rgb(color)).child(self.text(own.to_owned())))
    }

    fn listed(&self, place: Div, at: usize) -> Stateful<Div> {
        let file = &self.shown.diff.files[at];
        let viewed = self.tile.viewed.get(&file.path) == Some(&file.print);
        let row = place.id(self.id(format_args!("listed {at}"))).pl(self.px(Grid::LEAD + 16.)).pr(self.px(10.)).flex().items_center()
            .gap(self.px(6.)).cursor_pointer().hover(|row| row.bg(rgb(HIGHLIGHT)));
        self.pressed(row, move |viewer, id, window, cx| viewer.go_to_changed_file(id, at, window, cx))
            .child(self.letter(at))
            .child(self.name(at, if viewed { MUTED } else { INK }))
            .child(self.counts(file.added, file.removed))
            .when(viewed, |row| row.child(icons::CHECK.draw(self.px(12.), MUTED)))
    }

    fn file(&self, place: Div, at: usize, current: Option<(usize, Option<usize>)>, row: usize) -> Stateful<Div> {
        let file = &self.shown.diff.files[at];
        let is_current = current == Some((at, None));
        let folded = self.tile.view.folded.contains(&file.path);
        let viewed = self.tile.viewed.get(&file.path) == Some(&file.print);
        let group = self.id(format_args!("file {at} {row}"));
        let header = place.id(group.clone()).group(group.clone()).pl(self.px(Grid::LEAD)).pr(self.px(10.))
            .flex().items_center().gap(self.px(6.)).cursor_pointer();
        let mark = div().id(self.id(format_args!("viewed {at} {row}"))).flex_none().w(self.px(58.)).h_full().flex().items_center().gap(self.px(5.))
            .text_size(self.px(11.)).text_color(rgb(if viewed { INK } else { MUTED })).cursor_pointer()
            .hover(|mark| mark.text_color(rgb(INK))).active(|mark| mark.opacity(0.7))
            .child(div().size(self.px(12.)).flex().items_center().justify_center().rounded(self.corner(3.)).border_1()
                .border_color(rgb(if viewed { ACCENT } else { OUTLINE }))
                .when(viewed, |square| square.bg(rgb(ACCENT)).child(icons::CHECK.draw(self.px(10.), BOARD))))
            .child(self.text("Viewed"));
        let tip = self.tip("Viewed   V");
        let mark = self.pressed(mark, move |viewer, id, _, cx| { viewer.toggle_viewed(id, at, cx); }).tooltip(tip);
        self.pressed(header, move |viewer, id, window, cx| viewer.toggle_changed_file(id, at, window, cx))
            .when(row != 0, |header| header.child(div().absolute().top_0().left_0().w_full().h(px(1.)).bg(rgb(HAIRLINE))))
            .when(is_current, |header| header.child(self.bar()))
            .child(if folded { icons::RIGHT } else { icons::DOWN }.draw(self.px(12.), MUTED))
            .child(self.letter(at))
            .child(self.name(at, INK).font_weight(FontWeight::MEDIUM))
            .child(self.counts(file.added, file.removed))
            .child(div().flex_1())
            .children(self.buttons((at, None), row, is_current, group))
            .child(mark)
    }

    fn hunk(&self, place: Div, (file, hunk): (usize, usize), current: bool) -> Stateful<Div> {
        let found = &self.shown.diff.files[file].hunks[hunk];
        let group = self.id(format_args!("hunk {file} {hunk}"));
        let lines = self.picked_lines(file, hunk).map(|count| if count == 1 { "1 line".into() } else { format!("{count} lines") });
        let header = place.id(group.clone()).group(group.clone()).pl(self.px(Grid::LEAD)).pr(self.px(10.)).flex().items_center()
            .gap(self.px(8.)).text_size(self.px(11.)).text_color(rgb(MUTED)).cursor_pointer();
        self.pressed(header, move |viewer, id, window, cx| viewer.enter_changes(id, Some((file, Some(hunk))), window, cx))
            .when(current, |header| header.child(self.bar()))
            .child(div().flex_none().when(current, |label| label.text_color(rgb(INK))).child(self.text(found.label.clone())))
            .children(found.state.map(|(text, color)| div().flex_none().text_color(rgb(color)).child(self.text(text))))
            .children(lines.map(|text| div().flex_none().text_color(rgb(ACCENT)).child(self.text(text))))
            .child(div().flex_1().min_w_0().truncate().font_family(settings::mono()).text_size(self.px(10.5)).child(self.text(found.place.clone())))
            .children(self.buttons((file, Some(hunk)), 0, current, group))
    }

    /// How many changed lines of a hunk are selected.
    fn picked_lines(&self, file: usize, hunk: usize) -> Option<usize> {
        let lines = &self.shown.diff.files[file].hunks[hunk].lines;
        let picked = self.look.review.picked_lines(&self.source, self.shown.number, (file, hunk), lines)?;
        Some(lines[picked].iter().filter(|line| line.mark != b' ').count())
    }

    /// The bar at the left of what the keys act on.
    fn bar(&self) -> Div {
        div().absolute().left_0().top_0().w(pixels(2. * self.layout.zoom)).h_full().bg(rgb(ACCENT))
    }

    fn tip(&self, text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut gpui::App) -> gpui::AnyView + 'static {
        let text = text.into();
        move |_, cx| cx.new(|_| Tip(text.clone(), px(11.))).into()
    }

    /// What can be done with a file or a hunk: over it while the pointer is there, and always on what the
    /// keys act on.
    fn buttons(&self, (file, hunk): (usize, Option<usize>), row: usize, current: bool, group: SharedString) -> Option<Div> {
        let model = &self.shown.model;
        let index = [Action::Stage, Action::Unstage].into_iter().find(|&action| model.offers(file, hunk, action));
        let discard = model.offers(file, hunk, Action::Discard);
        if !self.layout.has_buttons() || index.is_none() && !discard {
            return None;
        }
        if let Some((_, action)) = self.busy.iter().find(|(at, _)| *at == (file, hunk)) {
            let what = match action {
                Action::Stage => "Staging…",
                Action::Unstage => "Unstaging…",
                Action::Discard => "Discarding…",
            };
            return Some(div().flex_none().px(self.px(6.)).text_size(self.px(11.)).text_color(rgb(MUTED)).child(self.text(what)));
        }
        let asked = self.asked == Some((file, hunk));
        let button = |action: Action| {
            let asked = asked && action == Action::Discard;
            let (label, key) = match action {
                Action::Stage => ("Stage", "S"),
                Action::Unstage => ("Unstage", "U"),
                Action::Discard if asked => ("Discard?", if cfg!(target_os = "macos") { "⌘⌫" } else { "Ctrl+Backspace" }),
                Action::Discard => ("Discard", "R"),
            };
            let what = match hunk {
                _ if asked => format!("Discard   {key}"),
                Some(hunk) if self.picked_lines(file, hunk).is_some() => format!("{label} selected lines   {key}"),
                Some(_) => format!("{label} hunk   {key}"),
                None => format!("{label} file   Shift+{key}"),
            };
            let [surface, edge] = if asked { [ERROR; 2] } else { [RAISED, HAIRLINE] };
            let button = div().id(self.id(format_args!("{label} {file} {hunk:?} {row}"))).w(self.px(56.)).h(self.px(18.)).flex_none()
                .flex().items_center().justify_center().rounded(self.corner(5.)).bg(rgb(surface)).border_1().border_color(rgb(edge))
                .text_size(self.px(11.)).text_color(rgb(if asked { BOARD } else { INK }))
                .when(asked, |button| button.font_weight(FontWeight::MEDIUM))
                .cursor_pointer().active(|button| button.opacity(0.7))
                .when(!asked, |button| button.hover(|button| button.bg(rgb(HIGHLIGHT))))
                .tooltip(self.tip(what))
                .child(self.text(label));
            let seen = self.shown.clone();
            self.pressed(button, move |viewer, id, window, cx| viewer.press_change(id, action, &seen, (file, hunk), window, cx))
                .when(asked, |button| {
                    button.on_mouse_down_out(self.cx.listener(|viewer, _: &MouseDownEvent, _, cx| {
                        if viewer.review.drop_question() {
                            cx.notify();
                        }
                    }))
                })
        };
        let buttons = div().flex_none().flex().items_center().gap(self.px(4.))
            .children(index.map(button)).children(discard.then(|| button(Action::Discard)));
        Some(if current || asked { buttons } else { buttons.invisible().group_hover(group, |buttons| buttons.visible()) })
    }

    fn line(&self, place: Div, at: usize, (file, hunk, line): (usize, usize, usize), current: bool) -> Div {
        let found = &self.shown.diff.files[file].hunks[hunk].lines[line];
        let (sign, color) = match found.mark {
            b'+' => ("+", ADDED_MARK),
            b'-' => ("−", REMOVED_MARK),
            _ => ("", MUTED),
        };
        let (starts, indent) = self.tile.laid.as_ref().unwrap().rows.wrapped(at);
        let selected = self.look.review.selected(&self.source, self.shown.number, (file, hunk, line), found.text.len());
        let whole = selected.as_ref().is_some_and(|(_, whole)| *whole);
        let selected = selected.map(|(range, _)| range).filter(|_| !whole);
        let mut row = place.font_family(settings::mono()).text_size(self.px(f64::from(FONT))).whitespace_nowrap().overflow_hidden()
            .when(whole, |row| row.child(div().absolute().inset_0().bg(tint(ACCENT, 0x38))))
            .when(current, |row| row.child(self.bar()))
            // The whole of what is left of the text opens the line.
            .child(div().id(self.id(format_args!("line {at}"))).absolute().left_0().top_0().h_full().w(self.px(self.grid.text() - 3.))
                .cursor_pointer().text_color(rgb(MUTED)).hover(|numbers| numbers.text_color(rgb(INK)))
                .child(div().absolute().left(self.px(Grid::LEAD)).child(self.text(self.grid.numbers(found)))))
            .child(div().absolute().left(self.px(self.grid.sign())).text_color(rgb(color)).child(self.text(sign)));
        let mut from = 0;
        for (part, to) in starts.iter().copied().chain([found.text.len()]).enumerate() {
            let left = self.grid.text() + if part == 0 { 0. } else { indent as f64 * self.grid.advance };
            let text = if starts.is_empty() { found.text.clone() } else { found.text[from..to].to_owned().into() };
            let last = to == found.text.len();
            row = row.child(div().absolute().left(self.px(left)).top(self.px(part as f64 * rows::LINE)).flex().gap(self.px(10.))
                .child(self.text(text).highlights(spans(found, from..to, selected.as_ref())))
                .when(last && found.bare, |text| text.child(div().text_color(rgb(MUTED)).child(self.text("no line break at the end")))));
            from = to;
        }
        row
    }
}

/// What the tile says of what it does not show.
fn left_out(model: &Model) -> String {
    match model.more {
        _ if model.cut => "The rest is too long to show.".into(),
        1 => "1 more new file".into(),
        more => format!("{more} more new files"),
    }
}

/// The styles of the `part` of a line: the colors of its code, and what is under the words that
/// changed or are selected.
fn spans(line: &Line, part: Range<usize>, selected: Option<&Range<usize>>) -> Vec<(Range<usize>, HighlightStyle)> {
    let changed = tint(if line.mark == b'+' { ADDED_MARK } else { REMOVED_MARK }, if light() { 0x30 } else { 0x40 });
    let mut cuts: Vec<_> = line.colors.iter().map(|(range, _)| range).chain(&line.words).chain(selected)
        .flat_map(|range| [range.start, range.end]).filter(|at| part.contains(at)).chain([part.start, part.end]).collect();
    cuts.sort_unstable();
    cuts.dedup();
    cuts.windows(2).filter_map(|cut| {
        let at = cut[0];
        let color = line.colors.partition_point(|(range, _)| range.end <= at);
        let color = line.colors.get(color).filter(|(range, _)| range.contains(&at)).map(|(_, color)| rgb(*color).into());
        let word = line.words.partition_point(|range| range.end <= at);
        let under = if selected.is_some_and(|range| range.contains(&at)) {
            Some(rgb(SELECTED_TEXT))
        } else {
            line.words.get(word).filter(|range| range.contains(&at)).map(|_| changed)
        };
        (color.is_some() || under.is_some()).then(|| {
            let style = HighlightStyle { color, background_color: under.map(Into::into), ..HighlightStyle::default() };
            (at - part.start..cut[1] - part.start, style)
        })
    }).collect()
}

/// Where the thumb of a tile scrolled by `offset` sits, and how high it is: none when every row shows.
fn thumb(height: f64, page: f64, offset: f64) -> Option<(f64, f64)> {
    (height > page).then(|| {
        let size = (page * page / height).max(16.).min(page);
        ((page - size) * offset / (height - page), size)
    })
}

impl ChangesTiles {
    /// Draws the diff in the picture of its tile.
    pub(super) fn draw_small(&mut self, object: &BoardObject, pen: &mut Pen<'_>, window: &Window) -> Small<()> {
        let Some(layout) = Layout::new(object, whole(object), 1.) else { return Small::Drawn };
        let wants = self.wants(object);
        let unread = self.scope.is_some() && self.tiles.get(&object.id).is_none_or(|tile| tile.shown.is_none() && tile.retry.is_none());
        let shown = self.tiles.get_mut(&object.id).and_then(|tile| {
            let shown = tile.shown.clone()?;
            let grid = Grid::new(&shown.diff, window.text_system());
            tile.lay(layout, grid.columns(layout.width()));
            Some((tile, shown, grid))
        });
        let Some((tile, shown, grid)) = shown else {
            if unread {
                return Small::Waits(wants.then_some(()));
            }
            let style = pen.style(false, FontWeight::NORMAL, [12., 16.], MUTED);
            let notice = self.tiles.get(&object.id).and_then(|tile| tile.notice.as_deref());
            let lines = object.body().map_or(&[][..], |body| &body.lines);
            for (at, line) in notice.into_iter().chain(lines.iter().map(|line| &**line)).enumerate() {
                pen.words(line.to_owned(), style, [10., layout.body.y + 6. + at as f64 * 16.], layout.body.w - 16., 1);
            }
            return Small::Drawn;
        };
        let (scale, area) = (layout.scale, layout.rows());
        let point = pen.point();
        let text = |pen: &Pen<'_>, size: f64, color| pen.style(false, FontWeight::NORMAL, [size * scale, 16. * scale], color);
        let counts = |pen: &mut Pen<'_>, x: &mut f64, row: [f64; 2], added: usize, removed: usize| {
            for (count, sign, color) in [(added, '+', ADDED_MARK), (removed, '−', REMOVED_MARK)] {
                if count > 0 {
                    pen.say(x, row, format!("{sign}{count}"), text(pen, 11., color));
                    *x += pen.whole(5. * scale);
                }
            }
            *x -= pen.whole(5. * scale);
        };
        let diff = &shown.diff;
        let listed = diff.files.len() > 1;
        let (lead, gap) = (pen.whole(Grid::LEAD * scale), pen.whole(8. * scale));
        // As `paint` nests them.
        pen.within([area.x, layout.body.y], |pen| {
            let row = [layout.body.y, pen.whole(STRIP * scale) - point];
            pen.fill(Frame { y: layout.body.y + row[1], h: point, ..area }, HAIRLINE);
            let (pad, gap, between) = (pen.whole(5. * scale), pen.whole(6. * scale), pen.whole(3. * scale));
            let mut x = area.x + pen.whole((Grid::LEAD - 5.) * scale) + pad;
            let wide = layout.width() >= FILTERS;
            pen.say(&mut x, row, diff.title.clone(), text(pen, 11.5, INK));
            if diff.uncommitted && wide {
                x += between;
                pen.say(&mut x, row, "vs HEAD", text(pen, 11.5, MUTED));
            }
            x += between;
            pen.icon(&mut x, row, icons::DOWN, 12. * scale, MUTED);
            let count = diff.files.len() + shown.model.more;
            if count > 0 {
                x += pad + gap + if listed { pad } else { 0. };
                let files = if count == 1 { "1 file".into() } else { format!("{count} files") };
                pen.say(&mut x, row, files, text(pen, 11.5, MUTED));
                if listed {
                    x += between;
                    pen.icon(&mut x, row, if tile.view.unlisted { icons::RIGHT } else { icons::DOWN }, 12. * scale, MUTED);
                    x += pad;
                }
                x += gap;
                counts(pen, &mut x, row, diff.added, diff.removed);
            }
            if wide && listed {
                let (w, h) = (pen.whole(150. * scale), pen.whole(20. * scale));
                let field = Frame { x: pen.right() - lead - w, y: row[0] + (row[1] - h) / 2., w, h };
                pen.rounded(field, 5. * scale, PANEL, Some(HAIRLINE));
                let words = if tile.view.filter.is_empty() { "Filter files" } else { &tile.view.filter };
                let style = text(pen, 11., if tile.view.filter.is_empty() { MUTED } else { INK });
                pen.words(words.to_owned(), style, [field.x + point + pen.whole(7. * scale), field.y + (h - style.line) / 2.], w - 14. * scale, 1);
            }
        });
        let laid = tile.laid.as_ref().unwrap();
        let code = pen.style(true, FontWeight::NORMAL, [f64::from(FONT) * scale, rows::LINE * scale], INK);
        let letter = pen.style(true, FontWeight::MEDIUM, [11. * scale, 16. * scale], INK);
        pen.within([area.x, area.y], |pen| for at in laid.rows.visible(tile.offset, tile.offset + laid.page) {
            let y = area.y + (laid.rows.top(at) - tile.offset) * scale;
            let height = (laid.rows.top(at + 1) - laid.rows.top(at)) * scale;
            let band = Frame { y, h: height.min(area.y + area.h - y), ..area };
            if y < area.y || y + rows::LINE * scale > area.y + area.h {
                continue;
            }
            pen.within([area.x, y], |pen| match laid.rows.row(at) {
                Row::Listed(file) | Row::File(file) => {
                    let listed = matches!(laid.rows.row(at), Row::Listed(_));
                    let found = &diff.files[file];
                    let (row, gap) = ([y, height], pen.whole(6. * scale));
                    let mut x = area.x + if listed { pen.whole((Grid::LEAD + 16.) * scale) } else { lead };
                    if !listed {
                        pen.fill(band, HEADER);
                        pen.fill(Frame { h: point, ..band }, HAIRLINE);
                        let folded = tile.view.folded.contains(&found.path);
                        pen.icon(&mut x, row, if folded { icons::RIGHT } else { icons::DOWN }, 12. * scale, MUTED);
                        x += gap;
                    }
                    let mut from = x;
                    pen.say(&mut from, row, found.letter.0, Type { color: found.letter.1, ..letter });
                    x += pen.whole(12. * scale) + gap;
                    let weight = if listed { FontWeight::NORMAL } else { FontWeight::MEDIUM };
                    let style = |pen: &Pen<'_>, color| pen.style(false, weight, [11.5 * scale, 16. * scale], color);
                    let viewed = tile.viewed.get(&found.path) == Some(&found.print);
                    let own = found.name.rfind('/').map_or(0, |slash| slash + 1);
                    if own > 0 {
                        pen.say(&mut x, row, found.name[..own].to_owned(), style(pen, MUTED));
                    }
                    pen.say(&mut x, row, found.name[own..].to_owned(), style(pen, if listed && viewed { MUTED } else { INK }));
                    x += gap;
                    counts(pen, &mut x, row, found.added, found.removed);
                    if !listed {
                        let mut x = pen.right() - lead - pen.whole(58. * scale);
                        let side = pen.whole(12. * scale);
                        let square = Frame { x, y: y + (pen.whole(height) - side) / 2., w: side, h: side };
                        pen.rounded(square, 3. * scale, if viewed { ACCENT } else { HEADER }, Some(if viewed { ACCENT } else { OUTLINE }));
                        x += side + pen.whole(5. * scale);
                        pen.say(&mut x, row, "Viewed", text(pen, 11., if viewed { INK } else { MUTED }));
                    }
                }
                Row::Hunk(file, hunk) => {
                    let found = &diff.files[file].hunks[hunk];
                    pen.shade(band, INK, 0x0a);
                    let mut x = area.x + lead;
                    pen.say(&mut x, [y, height], found.label.clone(), text(pen, 11., MUTED));
                    if let Some((state, color)) = found.state {
                        x += gap;
                        pen.say(&mut x, [y, height], state, text(pen, 11., color));
                    }
                    x += gap;
                    let style = pen.style(true, FontWeight::NORMAL, [10.5 * scale, 16. * scale], MUTED);
                    pen.words(found.place.clone(), style, [x, y + (height - style.line) / 2.], area.x + area.w - lead - x, 1);
                }
                Row::Notice(_) | Row::More => {
                    let (words, left) = if let Row::Notice(file) = laid.rows.row(at) {
                        (diff.files[file].notice.unwrap_or_default().into(), Grid::LEAD + 20.)
                    } else {
                        (left_out(&shown.model), Grid::LEAD)
                    };
                    let mut x = area.x + left * scale;
                    pen.say(&mut x, [y, height], words, text(pen, 11.5, MUTED));
                }
                Row::Line(file, hunk, line) => {
                    let found = &diff.files[file].hunks[hunk].lines[line];
                    let (surface, color) = match found.mark {
                        b'+' => (Some(ADDED_SURFACE), ADDED_MARK),
                        b'-' => (Some(REMOVED_SURFACE), REMOVED_MARK),
                        _ => (None, MUTED),
                    };
                    if let Some(surface) = surface {
                        pen.fill(band, surface);
                        pen.words(if found.mark == b'+' { "+" } else { "−" }, Type { color, ..code }, [area.x + grid.sign() * scale, y], 12. * scale, 1);
                    }
                    pen.words(grid.numbers(found), Type { color: MUTED, ..code }, [area.x + Grid::LEAD * scale, y], grid.sign() * scale, 1);
                    let (starts, indent) = laid.rows.wrapped(at);
                    let mut from = 0;
                    for (part, to) in starts.iter().copied().chain([found.text.len()]).enumerate() {
                        let left = grid.text() + if part == 0 { 0. } else { indent as f64 * grid.advance };
                        let top = y + part as f64 * rows::LINE * scale;
                        if top + rows::LINE * scale <= area.y + area.h {
                            let runs = runs(found, from..to, code);
                            pen.runs(found.text[from..to].to_owned().into(), runs, code, [area.x + left * scale, top], area.w - left * scale, 1, 0.);
                        }
                        from = to;
                    }
                }
            });
        });
        if let Some((top, height)) = thumb(laid.rows.height(), laid.page, tile.offset) {
            pen.rounded(Frame { x: pen.right() - pen.whole(2.) - pen.whole(3.), y: area.y + top * scale, w: 3., h: height * scale }, 1.5, OUTLINE, None);
        }
        Small::Drawn
    }
}

/// The stretches of the `part` of a line, each in its color.
fn runs(line: &Line, part: Range<usize>, style: Type) -> Vec<Run> {
    let mut runs = Vec::new();
    let mut at = part.start;
    for (range, color) in &line.colors {
        let (from, to) = (range.start.max(at), range.end.min(part.end));
        if from >= to {
            continue;
        }
        if at < from {
            runs.push((from - at, style.font, style.color));
        }
        runs.push((to - from, style.font, *color));
        at = to;
    }
    if at < part.end {
        runs.push((part.end - at, style.font, style.color));
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(lines: usize, change: &str) -> String {
        let lines: String = (1..=lines).map(|line| format!("+{}\n", if line == 50 { change.to_owned() } else { format!("line {line}") })).collect();
        let head = |name: &str, lines: usize| format!(
            "diff --git a/{name} b/{name}\nnew file mode 100644\nindex 0000000..1111111\n--- /dev/null\n+++ b/{name}\n@@ -0,0 +1,{lines} @@\n",
        );
        format!("{}{}{}+short\n", head("long.txt", lines.matches('\n').count()), lines, head("z.txt", 1))
    }

    /// Hands a tile of 300 by 200 px what a read of `patch` gave.
    fn read(tiles: &mut ChangesTiles, patch: &str) {
        tiles.reads += 1;
        let number = tiles.reads;
        let ((_, _cancel), (_, ended)) = (channel::bounded(1), channel::bounded(1));
        tiles.tiles.entry("obj".into()).or_default().job = Some(Job { _cancel, ended, number });
        let comparison = Comparison { base: "HEAD".into(), ..Comparison::default() };
        let model = Model::of_host(patch.into(), "/r".into(), false, &comparison);
        let diff = Diff::new(&model, &comparison, "/r");
        tiles.complete("obj", number, Ok((model, diff)));
        let layout = Layout { body: Frame { x: 0., y: 0., w: 300., h: 200. }, zoom: 1., scale: 1. };
        tiles.tiles.get_mut("obj").unwrap().lay(layout, 40);
    }

    fn at_top(tiles: &ChangesTiles) -> Row {
        let tile = &tiles.tiles["obj"];
        let rows = &tile.laid.as_ref().unwrap().rows;
        rows.row(rows.at(tile.offset).unwrap())
    }

    #[test]
    fn a_press_below_the_last_line_is_on_none_and_a_drag_there_stays_on_it() {
        let mut tiles = ChangesTiles::default();
        read(&mut tiles, &patch(1, ""));
        let tile = &tiles.tiles["obj"];
        let (rows, diff) = (&tile.laid.as_ref().unwrap().rows, &tile.shown.as_ref().unwrap().diff);
        let aimed = |y: f64, near| rows.aimed(diff, y, near).map(|(row, y)| (rows.row(row), y < rows.height()));
        let last = Some((Row::Line(1, 0, 0), true));
        assert_eq!(aimed(rows.height() - 2., None), last);
        for below in [0., 90., 300.] {
            assert_eq!((aimed(rows.height() + below, None), aimed(rows.height() + below, Some((1, 0)))), (None, last), "{below}");
        }
    }

    #[test]
    fn a_new_reading_keeps_the_line_at_the_top_and_the_same_one_keeps_the_picture() {
        let mut tiles = ChangesTiles::default();
        read(&mut tiles, &patch(200, "before"));
        assert!(tiles.scroll("obj", 100.));
        let Row::Line(0, 0, line) = at_top(&tiles) else { panic!("{:?}", at_top(&tiles)) };
        read(&mut tiles, &format!("{}{}", patch(3, "").replace("long.txt", "added.txt"), patch(200, "before")).replace("z.txt", "zz.txt"));
        let Row::Line(file, 0, now) = at_top(&tiles) else { panic!("{:?}", at_top(&tiles)) };
        let shown = tiles.shown("obj").unwrap();
        assert_eq!((shown.diff.files[file].path.as_str(), now), ("long.txt", line));

        read(&mut tiles, &patch(200, "before"));
        let version = tiles.version("obj");
        read(&mut tiles, &patch(200, "before"));
        assert_eq!(tiles.version("obj"), version, "nothing to draw again");
        read(&mut tiles, &patch(200, "after"));
        assert_ne!(tiles.version("obj"), version);
    }

    #[test]
    fn a_viewed_file_folds_until_it_changes() {
        let mut tiles = ChangesTiles::default();
        read(&mut tiles, &patch(200, "before"));
        let (viewed, now) = tiles.toggle_viewed("obj", 0).unwrap();
        assert!(now && tiles.is_folded("obj", 0) && viewed.contains_key("long.txt"));
        read(&mut tiles, &patch(200, "before"));
        assert!(tiles.is_folded("obj", 0));
        // It opens for what is new in it, and its mark goes with the next one.
        read(&mut tiles, &patch(200, "after"));
        assert!(!tiles.is_folded("obj", 0));
        let (viewed, _) = tiles.toggle_viewed("obj", 1).unwrap();
        assert_eq!(viewed.keys().collect::<Vec<_>>(), ["z.txt"]);
        assert_eq!(tiles.toggle_viewed("obj", 1).unwrap(), (Viewed::new(), false));
        assert!(!tiles.is_folded("obj", 1));
    }

    #[test]
    fn keys_bring_what_they_come_to_into_view() {
        let mut tiles = ChangesTiles::default();
        read(&mut tiles, &patch(200, "before"));
        tiles.pick_first("obj");
        tiles.step("obj", true, true);
        read(&mut tiles, &patch(200, "before"));
        assert_eq!(tiles.current("obj"), Some((1, Some(0))));
        assert!(tiles.sees("obj", 1, Some(0)));
        tiles.step("obj", false, false);
        read(&mut tiles, &patch(200, "before"));
        assert_eq!((tiles.current("obj"), at_top(&tiles)), (Some((0, Some(0))), Row::File(0)));
    }

    #[test]
    fn a_line_shows_its_colors_its_changed_words_and_what_is_selected() {
        let line = Line {
            mark: b'+', old: 0, new: 1, text: "let total = 2;".into(), columns: 14,
            colors: vec![(0..3, 1), (12..13, 2)], words: vec![4..9, 12..13], bare: false,
        };
        let styles = |part, selected: Option<Range<usize>>| {
            spans(&line, part, selected.as_ref()).into_iter()
                .map(|(range, style)| (range, style.color.is_some(), style.background_color)).collect::<Vec<_>>()
        };
        let (word, selected) = (Some(tint(ADDED_MARK, 0x40).into()), Some(rgb(SELECTED_TEXT).into()));
        assert_eq!(styles(0..14, None), [(0..3, true, None), (4..9, false, word), (12..13, true, word)]);
        // The second row of a wrapped line counts from its own start.
        assert_eq!(styles(10..14, None), [(2..3, true, word)]);
        assert_eq!(styles(0..14, Some(2..6)), [
            (0..2, true, None), (2..3, true, selected), (3..4, false, selected), (4..6, false, selected), (6..9, false, word), (12..13, true, word),
        ]);
    }

    #[test]
    fn the_thumb_reaches_both_ends_and_stays_large_enough_to_see() {
        assert_eq!(thumb(100., 100., 0.), None);
        assert_eq!(thumb(400., 100., 0.), Some((0., 25.)));
        assert_eq!(thumb(400., 100., 300.), Some((75., 25.)));
        assert_eq!(thumb(1e6, 100., 1e6 - 100.), Some((84., 16.)));
    }
}
