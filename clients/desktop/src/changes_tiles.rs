use super::code_tiles::{Layout, PreviewTiles, ROW, Read, ResultCode, Source, preview_rows};
use super::{MONO, Viewer, center, pixels};
use crate::palette::{HAIRLINE, INK, MUTED, OUTLINE, RAISED};
use easl_desktop::{
    BoardObject, ChangesRequest, CodePreview, EditAction, Frame, Kind, Link, PreviewError, Scene,
    TransportError, changes_preview,
};
use gpui::{
    ClickEvent, Context, Div, MouseButton, MouseDownEvent, SharedString, Window, div, prelude::*, px, rgb,
};
use smol::channel::Sender;

/// The diff's one-column marker, set apart from its text.
const MARKER: f32 = 16.;
const ADDED_SURFACE: u32 = 0x183427;
const ADDED_MARK: u32 = 0x7bd89c;
const REMOVED_SURFACE: u32 = 0x382326;
const REMOVED_MARK: u32 = 0xe88e91;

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
        // Every prop a diff depends on is in the revision.
        (object.kind == Kind::Changes).then_some(0)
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

    fn paint(
        object: &BoardObject,
        layout: Layout,
        window: &CodePreview,
        offset: f64,
        cx: Option<&Context<Viewer>>,
    ) -> Div {
        paint(object, layout, window, offset, cx)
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

/// The file a `diff --git a/x b/y` header names: `y`, or `x → y` for a rename.
fn file_name(text: &str) -> String {
    let rest = text.split_once(' ').map_or(text, |(_, rest)| rest);
    let rest = rest.strip_prefix("--git ").or_else(|| rest.strip_prefix("--cc ")).unwrap_or(rest);
    match rest.strip_prefix("a/").zip(rest.rfind(" b/")) {
        Some((_, split)) if split >= 2 => {
            let (old, new) = (&rest[2..split], &rest[split + 3..]);
            if old == new { new.to_owned() } else { format!("{old} → {new}") }
        }
        _ => rest.to_owned(),
    }
}

fn row(text: &SharedString, in_hunk: bool) -> Div {
    let row = div().relative().h(pixels(ROW)).flex();
    let line = |text: SharedString| div().flex_1().min_w_0().pr_2().truncate().child(text);
    let marked = |marker: &'static str, color| {
        div().w(px(MARKER)).flex_none().flex().justify_center().text_color(rgb(color)).child(marker)
    };
    match kind(text, in_hunk) {
        Line::File => row
            .bg(rgb(RAISED))
            .px_2()
            .text_color(rgb(INK))
            .font_weight(gpui::FontWeight::MEDIUM)
            .child(div().flex_1().min_w_0().truncate().child(file_name(text))),
        Line::Hunk => row
            .text_color(rgb(MUTED))
            .child(div().absolute().top_0().left_0().w_full().h(px(1.)).bg(rgb(HAIRLINE)))
            .child(div().w(px(MARKER)).flex_none())
            .child(line(text.clone())),
        Line::Meta => row.text_color(rgb(MUTED)).child(div().w(px(MARKER)).flex_none()).child(line(text.clone())),
        Line::Context => row
            .text_color(rgb(INK))
            .child(div().w(px(MARKER)).flex_none())
            .child(line(text[1..].to_owned().into())),
        Line::Added => row
            .bg(rgb(ADDED_SURFACE))
            .text_color(rgb(INK))
            .child(div().absolute().left_0().w(px(2.)).h(pixels(ROW)).bg(rgb(ADDED_MARK)))
            .child(marked("+", ADDED_MARK))
            .child(line(text[1..].to_owned().into())),
        Line::Removed => row
            .bg(rgb(REMOVED_SURFACE))
            .text_color(rgb(INK))
            .child(marked("-", REMOVED_MARK))
            .child(line(text[1..].to_owned().into())),
    }
}

fn paint(
    object: &BoardObject,
    layout: Layout,
    window: &CodePreview,
    offset: f64,
    cx: Option<&Context<Viewer>>,
) -> Div {
    let mut diff = div()
        .pt(px(4.))
        .font_family(MONO)
        .text_size(px(11.))
        .line_height(pixels(ROW));
    if layout.header {
        diff = diff.child(
            div()
                .h(pixels(ROW))
                .px_2()
                .truncate()
                .text_color(rgb(MUTED))
                .child(object.body().unwrap().lines.join("  ·  ")),
        );
    }
    if window.total == 0 {
        return diff.child(div().px_2().text_color(rgb(MUTED)).child("No changes"));
    }
    let first = offset.floor() as usize + 1;
    let total = preview_rows(window);
    let interaction = cx.zip(window.changes.as_ref()).map(|(cx, nav)| {
        (cx, nav, SharedString::from(object.id.clone()))
    });
    let mut rows = div().relative().h(pixels(layout.rows.h)).overflow_hidden().child(
        div()
            .absolute()
            .w_full()
            .top(pixels(-offset.fract() * ROW))
            .children(
                (first..first + layout.count + usize::from(offset.fract() > 0.)).filter_map(|line| {
                    if line == window.total + 1 && line <= total {
                        return Some(
                            div()
                                .h(pixels(ROW))
                                .px_2()
                                .truncate()
                                .text_color(rgb(MUTED))
                                .child("Diff cut at preview limit")
                                .into_any_element(),
                        );
                    }
                    let index = line.checked_sub(window.start)?;
                    let target = window.changes.as_ref().and_then(|nav| nav.target(index));
                    let item = row(window.lines.get(index)?, target.is_some());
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
            ),
    );
    if let Some((top, height)) = thumb(total, layout.count, offset, layout.rows.h) {
        rows = rows.child(
            div()
                .absolute()
                .right(px(2.))
                .top(pixels(top))
                .w(px(3.))
                .h(pixels(height))
                .rounded(px(1.5))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::{TILE, contrast};
    use serde_json::json;
    use std::time::Instant;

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
        assert_eq!(ChangesSource::key(&board.objects[0]), Some(0));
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
    fn a_diff_paints_until_its_revision_changes_and_then_reads_again() {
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
        assert!(matches!(tiles.observe(changes, layout), (None, Some(_))), "a new revision reads again");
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
        assert_eq!(file_name("diff --git a/src/app.rs b/src/app.rs"), "src/app.rs");
        assert_eq!(file_name("diff --git a/old name.rs b/new name.rs"), "old name.rs → new name.rs");
        assert_eq!(file_name("diff --cc src/merge.rs"), "src/merge.rs");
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
