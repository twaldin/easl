use super::code_tiles::{Layout, PreviewTiles, Read, ResultCode, Source, preview_rows};
use super::miniature::{Pen, Type};
use super::changes_actions::{Action, BUTTONS_WIDTH, Mark, Review, header_name, unquoted};
use super::{Viewer, ZoomText, center, pixels};
use crate::palette::{ADDED_MARK, ADDED_SURFACE, REMOVED_MARK, REMOVED_SURFACE, ACCENT, BOARD, ERROR, HAIRLINE, HIGHLIGHT, INK, MUTED, OUTLINE, RAISED, TILE, rgb};
use easl_desktop::{
    BoardObject, ChangesRequest, CodePreview, EditAction, Frame, Kind, Link, PreviewError, Scene,
    TransportError, changes_preview,
};
use gpui::{
    ClickEvent, Context, Div, FontWeight, MouseButton, MouseDownEvent, SharedString, Stateful, Window, div,
    prelude::*, px, };
use smol::channel::Sender;

/// The diff's one-column marker, set apart from its text.
const MARKER: f32 = 16.;

pub(super) struct ChangesSource;

/// Live diffs of changes tiles: the windows, cache, workers, retries and wheel rules of code
/// tiles, over `changes.preview`.
pub(super) type ChangesTiles = PreviewTiles<ChangesSource>;

impl Source for ChangesSource {
    const METHOD: &'static str = "changes.preview";
    // A tile whose props name no reviewable diff (no repository, head and ref both, a path
    // outside the repository) reads the same until its revision changes.
    const PERMANENT: &'static [&'static str] = &["not_found", "refused", "invalid_params"];

    fn notice(error: &PreviewError) -> Option<&str> {
        let PreviewError::Transport(TransportError::Server { code, message }) = error else {
            return None;
        };
        (code == "not_found"
            || (code == "invalid_params" && message == "invalid base revision"))
            .then_some(message.as_str())
    }

    fn key(object: &BoardObject) -> Option<u64> {
        object.code_source.filter(|_| object.kind == Kind::Changes)
    }

    fn tiles(viewer: &mut Viewer) -> &mut PreviewTiles<Self> {
        &mut viewer.changes
    }

    async fn read(link: Link, read: Read, cancel: Sender<()>) -> ResultCode {
        let request = ChangesRequest {
            board: &read.board,
            opening: &read.opening,
            id: &read.id,
            rev: read.rev,
            start: read.start,
        };
        changes_preview(&link, request, cancel.closed()).await
    }
}

fn matching_review<'a>(scene: &'a Scene, base: &str) -> Option<(&'a str, Frame)> {
    scene.on_board().find_map(|object| {
        if object.review_base.as_deref() != Some(base)
            || object.file_root.as_deref().is_some_and(|root| !matches!(root, "" | ".") && root != scene.root)
            || object.archived()
        {
            return None;
        }
        Some((object.id.as_str(), object.drawable_frame()?))
    })
}

impl Viewer {
    pub(super) fn review_epoch(&mut self) -> Option<u64> {
        if self.edits.busy() {
            return None;
        }
        let epoch = self.edit_scene().filter(|scene| !scene.closed).map(|scene| scene.epoch);
        if epoch.is_none() {
            self.edits.notice = Some("Board editing is unavailable.".into());
        }
        epoch
    }

    pub(super) fn review_changes(&mut self, base: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(epoch) = self.review_epoch() else { return };
        let base = if base == "head" { "HEAD" } else { base };
        self.leave_tile(window, cx);
        if let Some((id, frame)) = matching_review(self.scene.as_ref().unwrap(), base) {
            let id = id.to_owned();
            self.edits.notice = None;
            self.show_link_target_in(&id, frame, self.navigation_viewport(window));
            self.changes.refresh(&id);
            self.review.forget(&id);
            return;
        }
        let [x, y] = self.camera.world(center(self.navigation_viewport(window)));
        let frame = Frame { x: x - 300., y: y - 190., w: 600., h: 380. };
        let edit = self.edits.author(epoch, EditAction::CreateChanges { frame, base: base.to_owned() });
        self.send_edit(edit);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    /// `diff --git a/x b/x`: a file starts.
    File,
    /// `index`, modes, renames, `--- a/x`, `+++ b/x`, `Binary files … differ`, `\ No newline`.
    Meta,
    /// `@@ -1,7 +1,8 @@`.
    Hunk,
    Context,
    Added,
    Removed,
}

fn kind(text: &str, in_hunk: bool) -> Line {
    const HEADERS: [&str; 6] = ["--- a/", "+++ b/", "--- \"a/", "+++ \"b/", "--- /dev/null", "+++ /dev/null"];
    if text.starts_with("diff --git ") || text.starts_with("diff --cc ") {
        Line::File
    } else if !in_hunk && HEADERS.iter().any(|header| text.starts_with(header)) {
        Line::Meta
    } else if text.starts_with("@@") {
        Line::Hunk
    } else {
        match text.as_bytes().first() {
            Some(b'+') => Line::Added,
            Some(b'-') => Line::Removed,
            Some(b' ') => Line::Context,
            _ => Line::Meta,
        }
    }
}

/// The file a `diff --git a/x b/y` header names: `y`, or `x → y` for a rename, which the rows `after` it
/// tell. The header alone does not: a name can have ` b/` in it.
fn file_name(text: &str, after: &[SharedString]) -> String {
    let rest = text.split_once(' ').map_or(text, |(_, rest)| rest);
    let rest = rest.strip_prefix("--git ").or_else(|| rest.strip_prefix("--cc ")).unwrap_or(rest);
    let about = after.iter().take(5).take_while(|line| !["diff ", "--- ", "@@ "].iter().any(|end| line.starts_with(end)));
    let named = |start: &str| about.clone().find_map(|line| unquoted(line.strip_prefix(start)?.as_bytes()));
    match named("rename from ").zip(named("rename to ")) {
        Some((old, new)) => format!("{old} → {new}"),
        None => header_name(rest.as_bytes()).unwrap_or_else(|| rest.to_owned()),
    }
}

/// The row `at` its place. `name` is the file's, in its header.
fn row(at: Div, text: &SharedString, in_hunk: bool, layout: Layout, name: impl FnOnce() -> String) -> Div {
    let (height, side, scale) = (pixels(layout.row()), pixels(8. * layout.zoom), layout.scale as f32);
    let gutter = px(MARKER * scale);
    let row = at.flex();
    let line = |text: SharedString| div().flex_1().min_w_0().pr(side).truncate().child(ZoomText::new(text, scale));
    let marked = |marker: &'static str, color| {
        div().w(gutter).flex_none().flex().justify_center().text_color(rgb(color)).child(ZoomText::new(marker, scale))
    };
    match kind(text, in_hunk) {
        Line::File => row
            .bg(rgb(RAISED))
            .px(side)
            .text_color(rgb(INK))
            .font_weight(gpui::FontWeight::MEDIUM)
            .child(div().flex_1().min_w_0().truncate()
                .child(ZoomText::new(name().replace(char::is_control, "\u{fffd}"), scale))),
        Line::Hunk => row
            .text_color(rgb(MUTED))
            .child(div().absolute().top_0().left_0().w_full().h(px(1.)).bg(rgb(HAIRLINE)))
            .child(div().w(gutter).flex_none())
            .child(line(text.clone())),
        Line::Meta => row.text_color(rgb(MUTED)).child(div().w(gutter).flex_none()).child(line(text.clone())),
        Line::Context => row
            .text_color(rgb(INK))
            .child(div().w(gutter).flex_none())
            .child(line(text[1..].to_owned().into())),
        Line::Added => row
            .bg(rgb(ADDED_SURFACE))
            .text_color(rgb(INK))
            .child(div().absolute().left_0().w(pixels(2. * layout.zoom)).h(height).bg(rgb(ADDED_MARK)))
            .child(marked("+", ADDED_MARK))
            .child(line(text[1..].to_owned().into())),
        Line::Removed => row
            .bg(rgb(REMOVED_SURFACE))
            .text_color(rgb(INK))
            .child(marked("-", REMOVED_MARK))
            .child(line(text[1..].to_owned().into())),
    }
}

/// One of a header's buttons.
fn button(
    (source, line): (&SharedString, usize), label: &'static str, action: Action, mark: &Mark, busy: bool, scale: f32,
    cx: &Context<Viewer>,
) -> Stateful<Div> {
    let asked = mark.asked && action == Action::Discard;
    let (model, file, hunk) = (mark.model, mark.file, mark.hunk);
    let surface = rgb(if asked { ERROR } else { HIGHLIGHT });
    div()
        .id(SharedString::from(format!("{source} {line} {}", if action == Action::Discard { "discard" } else { "index" })))
        .w(px(58. * scale))
        .h(px(14. * scale))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(2. * scale))
        .bg(surface)
        .border_1()
        .border_color(surface)
        .text_color(rgb(if asked { BOARD } else if busy { MUTED } else { INK }))
        .font_family(".SystemUIFont")
        .font_weight(if asked { FontWeight::MEDIUM } else { FontWeight::NORMAL })
        .when(!busy, |button| button.cursor_pointer().when(!asked, |button| button.hover(|button| button.border_color(rgb(OUTLINE)))))
        .child(ZoomText::new(label, scale))
        .on_mouse_down(MouseButton::Left, cx.listener({
            let source = source.clone();
            move |viewer, event: &MouseDownEvent, window, cx| {
                if viewer.content_hit(&source, event.position, window) {
                    cx.stop_propagation();
                }
            }
        }))
        .on_click(cx.listener({
            let source = source.clone();
            move |viewer, event: &ClickEvent, window, cx| {
                if let ClickEvent::Mouse(event) = event
                    && viewer.content_hit(&source, event.down.position, window)
                    && viewer.content_hit(&source, event.up.position, window)
                {
                    cx.stop_propagation();
                    viewer.press_change(&source, action, (model, file, hunk), window, cx);
                }
            }
        }))
        .when(asked, |button| {
            button.on_mouse_down_out(cx.listener(|viewer, _: &MouseDownEvent, _, cx| {
                if viewer.review.drop_question() {
                    cx.notify();
                }
            }))
        })
}

/// A file's or a hunk's header with what git has of it, and what it can do about it while the
/// pointer is over it or it is the current hunk.
fn header(
    item: Div, source: &SharedString, line: usize, mark: Mark, busy: bool, layout: Layout, cx: &Context<Viewer>,
) -> Stateful<Div> {
    let group = SharedString::from(format!("{source} {line}"));
    let surface = if mark.hunk.is_none() || mark.current { RAISED } else { TILE };
    let (side, scale) = (pixels(8. * layout.zoom), layout.scale as f32);
    let state = |text: &'static str| div().flex_none().pl(side).text_color(rgb(MUTED)).child(ZoomText::new(text, scale));
    let shown = mark.current || mark.asked;
    let index = mark.index.map(|action| {
        let label = if action == Action::Stage { "Stage" } else { "Unstage" };
        button((source, line), label, action, &mark, busy, scale, cx)
    });
    let discard = mark.discard.then(|| {
        button((source, line), if mark.asked { "Discard?" } else { "Discard" }, Action::Discard, &mark, busy, scale, cx)
    });
    let (model, file, hunk) = (mark.model, mark.file, mark.hunk);
    let source = source.clone();
    let mut item = item
        .bg(rgb(surface))
        .when(mark.current, |item| {
            item.child(div().absolute().left_0().top_0().w(pixels(2. * layout.zoom)).h_full().bg(rgb(ACCENT)))
        })
        .children(mark.state.map(|text| state(text).pr(side)))
        .id(group.clone())
        .group(group.clone())
        .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
            if !event.modifiers.shift && viewer.content_hit(&source, event.position, window) {
                cx.stop_propagation();
                viewer.enter_changes(&source, model, Some((file, hunk.unwrap_or(0))), window, cx);
            }
        }));
    if index.is_some() || discard.is_some() {
        let actions = div()
            .id(SharedString::from(format!("{group} actions")))
            .absolute()
            .right_0()
            .top(px(1.))
            .h(pixels(layout.row() - 1.))
            .pr(side)
            .flex()
            .items_center()
            .gap(side / 2.)
            .bg(rgb(surface))
            .children(mark.state.map(|text| state(text).pr(side / 2.)))
            .children(index)
            .children(discard);
        item = item.child(if shown {
            actions
        } else {
            actions.invisible().group_hover(group, |actions| actions.visible())
        });
    }
    item
}

/// What the tile's headers offer, from what git has of the diff.
#[derive(Clone, Copy)]
pub(super) struct Actions<'a> {
    pub review: &'a Review,
    /// A changes tile has the keyboard.
    pub keys: bool,
    pub busy: bool,
}

pub(super) fn paint(
    object: &BoardObject,
    layout: Layout,
    window: &CodePreview,
    offset: f64,
    actions: Option<(Actions<'_>, &Context<Viewer>)>,
) -> Div {
    let (side, scale) = (pixels(8. * layout.zoom), layout.scale as f32);
    let diff = layout.text(object);
    if window.total == 0 {
        return diff.child(div().px(side).text_color(rgb(MUTED)).child(ZoomText::new("No changes", scale)));
    }
    let first = offset.floor() as usize + 1;
    let total = preview_rows(window);
    let source = SharedString::from(object.id.clone());
    let interaction = actions.zip(window.changes.as_ref()).map(|((_, cx), nav)| (cx, nav, source.clone()));
    let actions = actions.filter(|_| layout.rows.w >= BUTTONS_WIDTH * layout.scale);
    let mut rows = layout.window()
            .children(
                (first..first + layout.count + usize::from(offset.fract() > 0.)).filter_map(|line| {
                    let place = || layout.place(line - first, offset);
                    if line == window.total + 1 && line <= total {
                        return Some(
                            place()
                                .px(side)
                                .truncate()
                                .text_color(rgb(MUTED))
                                .child(ZoomText::new("Diff cut at preview limit", scale))
                                .into_any_element(),
                        );
                    }
                    let index = line.checked_sub(window.start)?;
                    let target = window.changes.as_ref().and_then(|nav| nav.target(index));
                    let text = window.lines.get(index)?;
                    let mut mark = actions.filter(|_| target.is_none())
                        .and_then(|(actions, _)| actions.review.mark(&object.id, line - 1, actions.keys));
                    let name = mark.as_mut().and_then(|mark| mark.name.take());
                    let item = row(place(), text, target.is_some(), layout, || {
                        name.unwrap_or_else(|| file_name(text, &window.lines[index + 1..]))
                    });
                    if let Some((actions, cx)) = actions
                        && let Some(mark) = mark
                    {
                        return Some(header(item, &source, line, mark, actions.busy, layout, cx).into_any_element());
                    }
                    let Some((cx, nav, source)) = interaction.as_ref().filter(|_| target.is_some()) else {
                        return Some(item.into_any_element());
                    };
                    let nav = (*nav).clone();
                    let source = source.clone();
                    Some(
                        item.id((source.clone(), line))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, cx.listener({
                                let source = source.clone();
                                move |viewer, event: &MouseDownEvent, window, cx| {
                                    if !event.modifiers.shift
                                        && viewer.content_hit(&source, event.position, window)
                                    {
                                        cx.stop_propagation();
                                    }
                                }
                            }))
                            .on_click(cx.listener(move |viewer, event: &ClickEvent, window, cx| {
                                if let ClickEvent::Mouse(event) = event
                                    && event.down.click_count == 1
                                    && !event.down.modifiers.shift
                                    && viewer.content_hit(&source, event.down.position, window)
                                    && viewer.content_hit(&source, event.up.position, window)
                                    && let Some((path, line)) = nav.target(index)
                                {
                                    cx.stop_propagation();
                                    if let Some(line) = line {
                                        viewer.open_code_at(path, line, Some(nav.worktree()), window, cx);
                                    } else {
                                        viewer.link_notice = Some((
                                            source.to_string(),
                                            "This file has no working-tree version to open.",
                                        ));
                                        cx.notify();
                                    }
                                }
                            }))
                            .into_any_element(),
                    )
                }),
            );
    if let Some((top, height)) = thumb(total, layout.count, offset, layout.rows.h) {
        rows = rows.child(
            div()
                .absolute()
                .right(pixels(2. * layout.zoom))
                .top(pixels(top))
                .w(pixels(3. * layout.zoom))
                .h(pixels(height))
                .rounded(pixels(1.5 * layout.zoom))
                .bg(rgb(OUTLINE)),
        );
    }
    diff.child(rows)
}

/// Where a scrollable diff's thumb sits in its `height` px track: none when every row shows.
fn thumb(total: usize, shown: usize, offset: f64, height: f64) -> Option<(f64, f64)> {
    (total > shown).then(|| {
        let size = (height * shown as f64 / total as f64).max(12.).min(height);
        let travel = (total - shown) as f64;
        (((height - size) * offset / travel).clamp(0., height - size), size)
    })
}

/// Draws the diff in the picture of its tile.
pub(super) fn draw_small(window: &CodePreview, offset: f64, layout: Layout, pen: &mut Pen<'_>) {
    let (scale, row) = (layout.scale, layout.row());
    let style = pen.style(true, FontWeight::NORMAL, [11. * scale, row], MUTED);
    let gutter = f64::from(MARKER) * scale;
    if window.total == 0 {
        return pen.words("No changes", style, [9., layout.rows.y], layout.rows.w - 16., 1);
    }
    let first = offset.floor() as usize + 1;
    for line in first..first + layout.count {
        let Some(index) = line.checked_sub(window.start).filter(|index| *index < window.lines.len()) else { break };
        let text = &window.lines[index];
        let in_hunk = window.changes.as_ref().is_some_and(|nav| nav.target(index).is_some());
        let band = Frame { y: layout.rows.y + (line - first) as f64 * row, h: row, ..layout.rows };
        let (surface, mark, color, text) = match kind(text, in_hunk) {
            Line::File => (Some(RAISED), None, INK, file_name(text, &window.lines[index + 1..]).into()),
            Line::Hunk | Line::Meta => (None, None, MUTED, text.clone()),
            Line::Context => (None, None, INK, text[1..].to_owned().into()),
            Line::Added => (Some(ADDED_SURFACE), Some(("+", ADDED_MARK)), INK, text[1..].to_owned().into()),
            Line::Removed => (Some(REMOVED_SURFACE), Some(("-", REMOVED_MARK)), INK, text[1..].to_owned().into()),
        };
        if let Some(surface) = surface {
            pen.fill(band, surface);
        }
        if let Some((mark, color)) = mark {
            pen.fill(Frame { w: 2., ..band }, color);
            pen.words(mark, Type { color, ..style }, [band.x + gutter / 3., band.y], gutter, 1);
        }
        let left = if surface == Some(RAISED) { 8. } else { gutter };
        pen.words(text, Type { color, ..style }, [band.x + left, band.y], band.w - left - 8., 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::code_tiles::Request;
    use crate::palette::contrast;
    use serde_json::json;
    use std::time::Instant;

    impl ChangesTiles {
        fn observe(&mut self, object: &BoardObject, layout: Layout) -> (Option<Div>, Option<Request>) {
            self.observe_with(object, layout, |window, offset| paint(object, layout, window, offset, None))
        }
    }

    fn scene(rev: u64, opening: &str) -> Scene {
        let snapshot = json!({
            "board": "brd_test", "root": "/test", "opening": opening, "revision": rev,
            "objects": [{
                "id": "obj_changes", "type": "changes", "rev": rev, "z": 0,
                "frame": {"x": 0, "y": 0, "w": 400, "h": 300}, "props": {"paths": ["src"]},
            }, {
                "id": "obj_note", "type": "note", "rev": 1, "z": 1,
                "frame": {"x": 500, "y": 0, "w": 400, "h": 300}, "props": {"markdown": "Hi"},
            }],
        });
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    #[test]
    fn review_changes_does_not_reuse_a_tile_with_mixed_path_restrictions() {
        for (paths, unrestricted) in [(json!(["src", 5]), false), (json!(["", 5, null]), true)] {
            let snapshot = json!({
                "board": "brd_test", "root": "/test", "revision": 1,
                "objects": [{
                    "id": "obj_changes", "type": "changes", "rev": 1, "z": 0,
                    "frame": {"x": 0, "y": 0, "w": 400, "h": 300}, "props": {"paths": paths},
                }],
            });
            let board = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
            assert_eq!(matching_review(&board, "HEAD").is_some(), unrestricted);
        }
    }

    fn refused(code: &str, message: &str) -> Result<ResultCode, smol::channel::RecvError> {
        Ok(Err(PreviewError::Transport(TransportError::Server { code: code.into(), message: message.into() })))
    }

    #[test]
    fn a_bad_review_base_shows_a_notice_until_the_review_is_refreshed() {
        let board = scene(1, "one");
        let changes = &board.objects[0];
        let layout = Layout::new(changes, changes.frame, 1.).unwrap();
        let mut tiles = ChangesTiles::default();
        tiles.sync(Some((1, 1)), 1, Some(&board));
        tiles.begin();
        assert!(matches!(tiles.observe(changes, layout), (None, Some(_))));
        let slot = tiles.pending(changes);
        assert!(tiles.complete(slot, &changes.id, refused("not_found", "unknown commit \"missing\""), Instant::now()));
        tiles.begin();
        assert!(matches!(tiles.observe(changes, layout), (Some(_), None)));
        tiles.refresh(&changes.id);
        assert!(matches!(tiles.observe(changes, layout), (None, Some(_))));
    }

    fn window(total: usize) -> CodePreview {
        CodePreview {
            total,
            start: 1,
            lines: (0..total.min(easl_desktop::CODE_WINDOW)).map(|i| format!("+line {i}").into()).collect(),
            highlight: None,
            binary: false,
            truncated: false,
            changes: None,
        }
    }

    #[test]
    fn only_changes_tiles_read_diffs() {
        let board = scene(1, "one");
        assert!(ChangesSource::key(&board.objects[0]).is_some());
        assert_eq!(ChangesSource::key(&board.objects[1]), None);
        let mut tiles = ChangesTiles::default();
        tiles.sync(Some((1, 1)), 1, Some(&board));
        tiles.begin();
        let note = &board.objects[1];
        let layout = Layout::new(note, note.frame, 1.).unwrap();
        assert!(matches!(tiles.observe(note, layout), (None, None)));
    }

    #[test]
    fn an_older_host_falls_back_to_static_previews_without_retrying_until_reopened() {
        let board = scene(1, "one");
        let changes = &board.objects[0];
        let layout = Layout::new(changes, changes.frame, 1.).unwrap();
        let mut tiles = ChangesTiles::default();
        tiles.sync(Some((1, 1)), 1, Some(&board));
        tiles.begin();
        assert!(matches!(tiles.observe(changes, layout), (None, Some(_))));
        let slot = tiles.pending(changes);
        let unknown = refused("invalid_params", "unknown method changes.preview");
        assert!(tiles.complete(slot, &changes.id, unknown, Instant::now()), "one frame paints the fallback");
        for _ in 0..3 {
            tiles.begin();
            assert!(matches!(tiles.observe(changes, layout), (None, None)), "no retry, no idle work");
        }
        // Another method's refusal is not this one's.
        let reopened = scene(1, "two");
        tiles.sync(Some((1, 2)), 2, Some(&reopened));
        tiles.begin();
        assert!(matches!(tiles.observe(&reopened.objects[0], layout), (None, Some(_))));
        let slot = tiles.pending(&reopened.objects[0]);
        let other = refused("invalid_params", "unknown method code.preview");
        assert!(!tiles.complete(slot, &changes.id, other, Instant::now()));
        tiles.begin();
        assert!(matches!(tiles.observe(&reopened.objects[0], layout), (None, None)), "a bad request is permanent");
    }

    #[test]
    fn a_diff_paints_until_the_one_of_its_next_revision_is_read() {
        let board = scene(1, "one");
        let changes = &board.objects[0];
        let layout = Layout::new(changes, changes.frame, 1.).unwrap();
        let mut tiles = ChangesTiles::default();
        tiles.sync(Some((1, 1)), 1, Some(&board));
        tiles.begin();
        tiles.observe(changes, layout);
        let slot = tiles.pending(changes);
        assert!(tiles.complete(slot, &changes.id, Ok(Ok(window(3))), Instant::now()));
        tiles.begin();
        let (body, wanted) = tiles.observe(changes, layout);
        assert!(body.is_some() && wanted.is_none(), "a cached diff paints without reading");
        // A short diff never scrolls; the canvas keeps the wheel.
        assert!(!tiles.can_scroll(&changes.id, 1, 1., layout));

        // A transient failure keeps the painted diff.
        let edited = scene(2, "one");
        tiles.sync(Some((1, 1)), 2, Some(&edited));
        tiles.begin();
        let changes = &edited.objects[0];
        assert!(matches!(tiles.observe(changes, layout), (Some(_), Some(_))), "a new revision reads again");
        let slot = tiles.pending(changes);
        assert!(tiles.complete(slot, &changes.id, Ok(Ok(window(400))), Instant::now()));
        tiles.begin();
        assert!(tiles.observe(changes, layout).0.is_some());
        assert!(tiles.can_scroll(&changes.id, 2, 1., layout));
        assert!(!tiles.can_scroll(&changes.id, 1, 1., layout), "an old revision cannot claim the wheel");
        assert!(tiles.scroll(&changes.id, 2, 30., layout));
        let (body, wanted) = tiles.observe(changes, layout);
        assert!(body.is_some() && wanted.is_none());
        let slot = tiles.pending(changes);
        assert!(!tiles.complete(slot, &changes.id, refused("timeout", ""), Instant::now()));
        tiles.begin();
        assert!(tiles.observe(changes, layout).0.is_some(), "the diff stays through a transient failure");
    }

    #[test]
    fn rows_tell_file_headers_hunks_additions_removals_and_context_apart() {
        let kinds = [
            ("diff --git a/src/app.rs b/src/app.rs", Line::File),
            ("index 1a2b3c4..5d6e7f8 100644", Line::Meta),
            ("--- a/src/app.rs", Line::Meta),
            ("+++ b/src/app.rs", Line::Meta),
            ("--- /dev/null", Line::Meta),
            ("@@ -1,7 +1,8 @@ fn main() {", Line::Hunk),
            (" unchanged", Line::Context),
            ("-    removed", Line::Removed),
            ("+    added", Line::Added),
            // A removed `-- x` line or added `++ x` line is still a change.
            ("--- x", Line::Removed),
            ("+++ x", Line::Added),
            ("\\ No newline at end of file", Line::Meta),
            ("Binary files a/x.png and b/x.png differ", Line::Meta),
            ("new file mode 100644", Line::Meta),
        ];
        for (text, expected) in kinds {
            assert_eq!(kind(text, false), expected, "{text:?}");
        }
        assert_eq!(kind("--- a/source", true), Line::Removed);
        assert_eq!(kind("+++ /dev/null", true), Line::Added);
    }

    #[test]
    fn file_headers_name_the_file_or_its_rename() {
        let rows = |rows: &[&str]| rows.iter().map(|row| SharedString::from(row.to_string())).collect::<Vec<_>>();
        let edited = rows(&["index 1..2 100644", "--- a/x", "+++ b/x"]);
        assert_eq!(file_name("diff --git a/src/app.rs b/src/app.rs", &edited), "src/app.rs");
        let renamed = rows(&["similarity index 90%", "rename from old name.rs", "rename to new name.rs", "index 1..2 100644"]);
        assert_eq!(file_name("diff --git a/old name.rs b/new name.rs", &renamed), "old name.rs → new name.rs");
        assert_eq!(file_name("diff --cc src/merge.rs", &edited), "src/merge.rs");
        let quoted = r#"diff --git "a/say \"hi\".txt" "b/say \"hi\".txt""#;
        assert_eq!(file_name(quoted, &[]), r#"say "hi".txt"#);
        // No rename to `report`, and the next file's is not this one's.
        let next = rows(&["old mode 100644", "new mode 100755", "diff --git a/x b/y", "rename from x", "rename to y"]);
        assert_eq!(file_name("diff --git a/dir b/report b/dir b/report", &next), "dir b/report");
    }

    #[test]
    fn the_thumb_shows_only_when_rows_overflow_and_tracks_the_offset() {
        assert_eq!(thumb(10, 10, 0., 160.), None);
        assert_eq!(thumb(40, 10, 0., 160.), Some((0., 40.)));
        assert_eq!(thumb(40, 10, 30., 160.), Some((120., 40.)));
        // A long diff keeps a thumb big enough to see.
        assert_eq!(thumb(50_000, 10, 0., 160.).unwrap().1, 12.);
    }

    #[test]
    fn diff_colors_keep_text_and_markers_readable() {
        for (ink, surface) in [
            (INK, TILE),
            (INK, RAISED),
            (MUTED, TILE),
            (INK, ADDED_SURFACE),
            (ADDED_MARK, ADDED_SURFACE),
            (INK, REMOVED_SURFACE),
            (REMOVED_MARK, REMOVED_SURFACE),
        ] {
            assert!(contrast(ink, surface) >= 4.5, "{ink:06x} on #{surface:06x}");
        }
    }
}
