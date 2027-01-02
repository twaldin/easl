use super::{BODY_ZOOM, Selection};
use super::board_tabs::BoardKey;
use easl_desktop::{BoardObject, Camera, Frame, Scene};
use std::{borrow::Cow, collections::VecDeque, time::{Duration, Instant}};

const TARGET_BYTES: usize = 1024;
const LIMIT: usize = 64;
/// Steps by scrolling that are this close together are one Back.
const RUN: Duration = Duration::from_secs(1);
const MARGIN: f64 = 20.;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Target<'a> {
    Id(Cow<'a, str>),
    Key(Cow<'a, str>),
}

impl<'a> Target<'a> {
    pub(super) fn note(url: &'a str) -> Option<Self> {
        let (id, raw) = if let Some(raw) = url.strip_prefix("easl:object/") {
            (true, raw)
        } else {
            (false, url.strip_prefix("easl:key/")?)
        };
        if raw.len() > 3 * TARGET_BYTES || raw.contains(['/', '?', '#'])
            || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return None;
        }
        let value = if raw.contains('%') {
            let mut bytes = raw.bytes();
            let mut decoded = Vec::with_capacity(raw.len().min(TARGET_BYTES));
            while let Some(byte) = bytes.next() {
                decoded.push(if byte == b'%' {
                    let hi = char::from(bytes.next()?).to_digit(16)?;
                    let lo = char::from(bytes.next()?).to_digit(16)?;
                    (hi * 16 + lo) as u8
                } else {
                    byte
                });
                if decoded.len() > TARGET_BYTES {
                    return None;
                }
            }
            Cow::Owned(String::from_utf8(decoded).ok()?)
        } else {
            Cow::Borrowed(raw)
        };
        if value.is_empty() || value.len() > TARGET_BYTES || value.contains('\0') {
            return None;
        }
        Some(if id { Self::Id(value) } else { Self::Key(value) })
    }

    pub(super) fn resolve<'s>(
        &self,
        scene: &'s Scene,
        source: &str,
    ) -> Result<&'s BoardObject, &'static str> {
        if scene.closed || scene.object(source).is_none() {
            return Err("The source board is not open.");
        }
        let object = match self {
            Self::Id(id) => scene.object(id),
            Self::Key(key) => {
                let mut matches = scene.on_board().filter(|o| o.key.as_deref() == Some(key.as_ref()));
                let first = matches.next();
                if matches.next().is_some() {
                    return Err("More than one object on this board has that key.");
                }
                first
            }
        }
        .ok_or("Object not found on this board.")?;
        if object.archived() {
            return Err("The linked object is hidden.");
        }
        Ok(object)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Back,
    Forward,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Destination {
    step: Step,
    index: usize,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Focus {
    Canvas,
    Typing,
    Drawer { cursor: Option<String>, toured_ask: Option<String> },
}

pub(super) struct Origin {
    pub(super) camera: Camera,
    pub(super) selection: Selection,
    pub(super) focus: Focus,
}

/// Which rows a code tile shows: the first, and the line that it marks.
pub(super) type CodeView = (f64, Option<usize>);

/// A jump to another line in a code tile that was already on the board.
#[derive(Clone)]
pub(super) struct CodeJump {
    pub(super) id: String,
    /// None if the tile was not read yet.
    pub(super) before: Option<CodeView>,
    pub(super) after: CodeView,
}

struct Jump {
    before: Camera,
    selected: Selection,
    after: Camera,
    target: LandingSelection,
    boards: Option<(BoardKey, BoardKey)>,
    attention: Option<(Focus, Focus)>,
    code: Option<CodeJump>,
}

enum LandingSelection {
    Target(String),
    Pasted(Selection),
}

#[derive(Default)]
pub(super) struct History {
    jumps: VecDeque<Jump>,
    cursor: usize,
    pub(super) board: Option<BoardKey>,
    /// The line that the next jump goes to in its target.
    pub(super) code: Option<CodeJump>,
    /// When scrolling last stepped, if the last jump is that step's.
    run: Option<Instant>,
}

impl History {
    pub(super) fn jump(
        &mut self,
        camera: &mut Camera,
        selection: &mut Selection,
        after: Camera,
        target: &str,
        record: bool,
    ) {
        let code = self.code.take();
        if record
            && (code.is_some()
                || camera.offset != after.offset
                || camera.zoom() != after.zoom()
                || selection.single() != Some(target))
        {
            self.push(Jump {
                before: *camera,
                selected: std::mem::take(selection),
                after,
                target: LandingSelection::Target(target.to_owned()),
                boards: self.board.clone().map(|key| (key.clone(), key)),
                attention: None,
                code,
            });
        }
        *camera = after;
        selection.select(target);
    }

    /// A jump by a step of scrolling. Soon after another it takes that one on to `target`, so that one
    /// Back undoes both, unless the view or the selection is no longer where that one went.
    pub(super) fn scroll(&mut self, camera: &mut Camera, selection: &mut Selection, after: Camera, target: &str) {
        let runs = self.run.is_some_and(|last| last.elapsed() < RUN);
        let last = self.jumps.back_mut().filter(|jump| {
            runs && camera.offset == jump.after.offset && camera.zoom() == jump.after.zoom()
                && matches!(&jump.target, LandingSelection::Target(id) if selection.single() == Some(id))
        });
        if let Some(jump) = last {
            jump.after = after;
            jump.target = LandingSelection::Target(target.to_owned());
            self.code = None;
            *camera = after;
            selection.select(target);
        } else {
            self.jump(camera, selection, after, target, true);
        }
        self.run = Some(Instant::now());
    }

    pub(super) fn paste_reveal(&mut self, before: Camera, selected: &Selection, after: Camera, ids: &[String]) {
        if before.offset == after.offset && before.zoom() == after.zoom() {
            return;
        }
        let mut pasted = Selection::default();
        pasted.replace(ids.iter().map(String::as_str));
        self.push(Jump {
            before,
            selected: selected.clone(),
            after,
            target: LandingSelection::Pasted(pasted),
            boards: self.board.clone().map(|key| (key.clone(), key)),
            attention: None,
            code: None,
        });
    }

    fn push(&mut self, jump: Jump) {
        self.run = None;
        self.jumps.truncate(self.cursor);
        if self.jumps.len() == LIMIT {
            self.jumps.pop_front();
        }
        self.jumps.push_back(jump);
        self.cursor = self.jumps.len();
    }

    pub(super) fn attention(
        &mut self,
        origin: Origin,
        boards: Option<(BoardKey, BoardKey)>,
        after: Camera,
        target: &str,
        focus: Focus,
    ) {
        if boards.is_none() && origin.camera.offset == after.offset
            && origin.camera.zoom() == after.zoom() && origin.selection.single() == Some(target)
            && origin.focus == focus
        {
            return;
        }
        self.push(Jump {
            before: origin.camera,
            selected: origin.selection,
            after,
            target: LandingSelection::Target(target.to_owned()),
            boards: boards.or_else(|| self.board.clone().map(|key| (key.clone(), key))),
            attention: Some((origin.focus, focus)),
            code: None,
        });
    }

    pub(super) fn destination(
        &self, step: Step, available: impl Fn(&BoardKey) -> bool,
    ) -> Option<Destination> {
        let mut indices = match step {
            Step::Back => 0..self.cursor,
            Step::Forward => self.cursor..self.jumps.len(),
        };
        let matches = |&index: &usize| self.destination_board(Destination { step, index }).is_none_or(&available);
        let index = match step {
            Step::Back => indices.rev().find(matches),
            Step::Forward => indices.find(matches),
        }?;
        Some(Destination { step, index })
    }

    pub(super) fn destination_board(&self, dest: Destination) -> Option<&BoardKey> {
        let (before, after) = self.jumps[dest.index].boards.as_ref()?;
        Some(match dest.step { Step::Back => before, Step::Forward => after })
    }

    pub(super) fn is_attention(&self, dest: Destination) -> bool {
        self.jumps[dest.index].attention.is_some()
    }

    pub(super) fn focus(&self, dest: Destination) -> Option<Focus> {
        let (before, after) = self.jumps[dest.index].attention.as_ref()?;
        Some(match dest.step { Step::Back => before, Step::Forward => after }.clone())
    }

    /// The code tile that `dest` scrolls, and where to.
    pub(super) fn code(&self, dest: Destination) -> Option<(String, CodeView)> {
        let jump = self.jumps[dest.index].code.clone()?;
        Some((jump.id, match dest.step { Step::Back => jump.before?, Step::Forward => jump.after }))
    }

    /// The tiles that the jumps on `board` went to, the last one first, and the line in each.
    pub(super) fn landings<'a>(&'a self, board: &'a BoardKey) -> impl Iterator<Item = (&'a str, Option<usize>)> {
        self.jumps.iter().rev()
            .filter(move |jump| jump.boards.as_ref().is_some_and(|(_, after)| after == board))
            .filter_map(|jump| {
                let LandingSelection::Target(id) = &jump.target else { return None };
                Some((id.as_str(), jump.code.as_ref().and_then(|code| code.after.1)))
            })
    }

    #[cfg(test)]
    pub(super) fn can_step(&self, step: Step) -> bool {
        self.destination(step, |_| true).is_some()
    }

    pub(super) fn apply(
        &mut self,
        dest: Destination,
        camera: &mut Camera,
        selection: &mut Selection,
        scene: &Scene,
        anchor: [f64; 2],
    ) {
        self.run = None;
        let jump = &self.jumps[dest.index];
        let mut next = match dest.step {
            Step::Back => {
                self.cursor = dest.index;
                selection.restore(&jump.selected, scene);
                jump.before
            }
            Step::Forward => {
                self.cursor = dest.index + 1;
                match &jump.target {
                    LandingSelection::Target(target) if scene.object(target).is_some_and(|object| !object.archived()) => {
                        selection.select(target);
                    }
                    LandingSelection::Target(_) => selection.clear(),
                    LandingSelection::Pasted(pasted) => selection.restore(pasted, scene),
                }
                jump.after
            }
        };
        next.set_expanded_zoom(camera.expanded_zoom(), anchor);
        *camera = next;
    }

    #[cfg(test)]
    fn step(
        &mut self, step: Step, camera: &mut Camera, selection: &mut Selection, scene: &Scene, anchor: [f64; 2],
    ) -> bool {
        let Some(dest) = self.destination(step, |_| true) else { return false };
        self.apply(dest, camera, selection, scene, anchor);
        true
    }
}

fn room(extent: f64) -> f64 {
    extent - (2. * MARGIN).min(extent / 2.)
}

pub(super) fn reveal(mut camera: Camera, frame: Frame, viewport: Frame) -> Camera {
    if viewport.w <= 0. || viewport.h <= 0. {
        return camera;
    }
    let (w, h) = (room(viewport.w), room(viewport.h));
    let x = viewport.x + (viewport.w - w) / 2.;
    let y = viewport.y + (viewport.h - h) / 2.;
    let shown = camera.screen_frame(frame);
    if shown.x >= x && shown.x + shown.w <= x + w && shown.y >= y && shown.y + shown.h <= y + h {
        return camera;
    }
    if shown.w > w || shown.h > h {
        camera.zoom_to((w / frame.w).min(h / frame.h).min(1.), [x, y]);
    }
    camera.center_on(frame, viewport);
    camera
}

/// The slide of the view to a tile stepped to, which shows on which side of the last one it lies.
#[derive(Clone, Copy)]
pub(super) struct Glide {
    started: Instant,
    /// How far the view started from `to`, on screen.
    way: [f64; 2],
    shown: [f64; 2],
    pub(super) to: Camera,
}

impl Glide {
    const SECONDS: f64 = 0.16;

    /// From `from` to `to`, or none if the zoom changes: a jump. Only the last screenful of a long
    /// way is shown.
    pub(super) fn new(from: Camera, to: Camera, viewport: Frame) -> Option<Self> {
        let [x, y] = [from.offset[0] - to.offset[0], from.offset[1] - to.offset[1]];
        if from.zoom() != to.zoom() || x == 0. && y == 0. {
            return None;
        }
        let part = (viewport.w / x.abs()).min(viewport.h / y.abs()).min(1.);
        Some(Self { started: Instant::now(), way: [x * part, y * part], shown: to.offset, to })
    }

    /// Moves `camera` on. False at the end, or once something else has moved it.
    pub(super) fn advance(&mut self, camera: &mut Camera) -> bool {
        if camera.offset != self.shown || camera.zoom() != self.to.zoom() {
            return false;
        }
        let left = (1. - self.started.elapsed().as_secs_f64() / Self::SECONDS).max(0.).powi(3);
        camera.offset = [self.to.offset[0] + self.way[0] * left, self.to.offset[1] + self.way[1] * left];
        self.shown = camera.offset;
        left > 0.
    }

    /// Takes `camera` to the end at once, unless something else has moved it.
    pub(super) fn finish(self, camera: &mut Camera) {
        if camera.offset == self.shown && camera.zoom() == self.to.zoom() {
            camera.offset = self.to.offset;
        }
    }
}

pub(super) fn present(
    camera: Camera,
    scene: &Scene,
    stop: &BoardObject,
    viewport: Frame,
    authored: bool,
) -> Option<Camera> {
    let frame = stop.drawable_frame()?;
    if viewport.w <= 0. || viewport.h <= 0. {
        return None;
    }
    let mut landing = present_frame(camera, frame, viewport, authored);
    if stop.kind == easl_desktop::Kind::Terminal {
        let zoom = landing.zoom();
        let union = |other: Frame| {
            let x = frame.x.min(other.x);
            let y = frame.y.min(other.y);
            let w = (frame.x + frame.w).max(other.x + other.w) - x;
            let h = (frame.y + frame.h).max(other.y + other.h) - y;
            Frame { x, y, w, h }
        };
        if let Some(pair) = scene.objects.iter()
            .filter(|other| other.followed_terminal() == Some(&stop.id))
            .filter_map(BoardObject::drawable_frame)
            .map(union)
            .filter(|both| both.w * zoom <= room(viewport.w) && both.h * zoom <= room(viewport.h))
            .min_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h)))
        {
            landing = reveal(landing, pair, viewport);
        }
    }
    Some(landing)
}

fn present_frame(camera: Camera, frame: Frame, viewport: Frame, authored: bool) -> Camera {
    let from_overview = authored && camera.zoom() < BODY_ZOOM;
    let max_zoom = if from_overview { 1. } else { camera.zoom().min(1.) };
    let wide = close_up(camera, frame, viewport, max_zoom);
    let mut whole = camera;
    if from_overview {
        whole.fit(frame, viewport);
    } else {
        whole = reveal(camera, frame, viewport);
    }
    // Where all of it would show without its body, its top does with one.
    if whole.zoom() >= BODY_ZOOM || whole.zoom() >= wide.zoom() { whole } else { wide }
}

/// `frame` at `max_zoom`, or as wide as there is room for: in the middle, or from its top if the
/// rest does not fit.
pub(super) fn close_up(camera: Camera, frame: Frame, viewport: Frame, max_zoom: f64) -> Camera {
    show_at(camera, frame, viewport, (room(viewport.w) / frame.w).min(max_zoom))
}

/// `frame` at `zoom`: in the middle, or from its left top where the rest does not fit.
pub(super) fn show_at(mut camera: Camera, frame: Frame, viewport: Frame, zoom: f64) -> Camera {
    camera.zoom_to(zoom, [viewport.x, viewport.y]);
    camera.center_on(frame, viewport);
    let shown = camera.screen_frame(frame);
    let past = |start: f64, extent: f64, at: f64| (start + (extent - room(extent)) / 2. - at).max(0.);
    camera.pan([past(viewport.x, viewport.w, shown.x), past(viewport.y, viewport.h, shown.y)]);
    camera
}

/// Moves no further than it takes to show all of `frame`, or its top left if there is no room.
pub(super) fn pan_to(mut camera: Camera, frame: Frame, viewport: Frame) -> Camera {
    let shown = camera.screen_frame(frame);
    // The free slot of a new tile is that far from the edge of the view, which so stays where it is.
    let gap = super::placement::GAP * camera.zoom();
    let shift = |start: f64, size: f64, from: f64, extent: f64| {
        let margin = ((extent - room(extent)) / 2.).min(gap);
        let (least, most) = (from + margin - start, from + extent - margin - start - size);
        0f64.min(most).max(least)
    };
    camera.pan([
        shift(shown.x, shown.w, viewport.x, viewport.w),
        shift(shown.y, shown.h, viewport.y, viewport.h),
    ]);
    camera
}

/// Moves no further than it takes to show `frame`, which an agent opened from the tile at `source`. None while half of it
/// is in view already, unless the user looks at the source and still does then, and from where no tile can be read.
pub(super) fn glimpse(camera: Camera, frame: Frame, source: Option<Frame>, view: Frame) -> Option<Camera> {
    let seen = |camera: Camera, frame: Frame| {
        let shown = camera.screen_frame(frame);
        let along = |start: f64, side: f64, from: f64, room: f64| ((start + side).min(from + room) - start.max(from)).max(0.);
        along(shown.x, shown.w, view.x, view.w) * along(shown.y, shown.h, view.y, view.h) / (shown.w * shown.h)
    };
    if camera.zoom() < super::BODY_ZOOM || seen(camera, frame) >= 0.5 {
        return None;
    }
    let next = pan_to(camera, frame, view);
    source.is_none_or(|source| seen(camera, source) > 0. && seen(next, source) > 0.).then_some(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_tile_that_an_agent_opened_moves_the_view_only_for_one_who_looks_at_the_agent() {
        let view = Frame { x: 0., y: 0., w: 1000., h: 800. };
        let at = |x| Frame { x, y: 100., w: 600., h: 400. };
        let camera = Camera::default();
        let moved = glimpse(camera, at(750.), Some(at(0.)), view).unwrap();
        let shown = moved.screen_frame(at(750.));
        assert!(shown.x + shown.w <= 1000. && moved.screen_frame(at(0.)).right() > 0., "{shown:?}");
        assert!(glimpse(camera, at(500.), Some(at(0.)), view).is_none(), "most of it is in view");
        assert!(glimpse(camera, at(750.), Some(at(-5000.)), view).is_none(), "the user is elsewhere");
        assert!(glimpse(camera, at(5000.), Some(at(0.)), view).is_none(), "the agent would go out of view");
        assert!(glimpse(camera, at(5000.), None, view).is_some());
    }

    #[test]
    fn a_step_slides_to_its_tile_and_leaves_the_view_to_whatever_else_moves_it() {
        let view = Frame { x: 0., y: 0., w: 1000., h: 800. };
        let at = |x| {
            let mut camera = Camera::default();
            camera.offset = [x, 40.];
            camera
        };
        let mut camera = at(-4000.);
        let mut glide = Glide::new(at(0.), camera, view).unwrap();
        assert!(glide.advance(&mut camera));
        assert!(camera.offset[0] > -4000. && camera.offset[0] <= -3000., "{:?}", camera.offset);
        let mut keyed = camera;
        glide.finish(&mut keyed);
        assert_eq!(keyed.offset, [-4000., 40.]);

        let mut scrolled = camera;
        scrolled.pan([0., 25.]);
        let there = scrolled.offset;
        assert!(!glide.advance(&mut scrolled));
        glide.finish(&mut scrolled);
        assert_eq!(scrolled.offset, there);

        glide.started -= std::time::Duration::from_secs(1);
        assert!(!glide.advance(&mut camera));
        assert_eq!(camera.offset, [-4000., 40.]);
    }

    #[test]
    fn note_targets_decode_once_and_reject_malformed_urls() {
        assert_eq!(Target::note("easl:key/team%2f%23%E2%98%83%3F+%2520"), Some(Target::Key("team/#☃?+%20".into())));
        assert_eq!(Target::note("easl:object/obj_page"), Some(Target::Id("obj_page".into())));
        assert_eq!(Target::note("easl:key/a%20b"), Some(Target::Key("a b".into())));
        for url in ["easl:key/", "easl:key/%", "easl:key/%FF", "easl:key/%00", "easl:key/a?zoom=2", "easl:key/a#b", "easl:key/a/b", "easl:key/a b", "easl://brd_other/obj_page", "https://example.com/"] {
            assert_eq!(Target::note(url), None, "{url}");
        }
        assert!(Target::note(&format!("easl:key/{}", "%41".repeat(1024))).is_some());
        assert!(Target::note(&format!("easl:key/{}", "é".repeat(513))).is_none());
    }

    #[test]
    fn a_new_tile_moves_the_view_no_further_than_it_takes_to_show_it() {
        let view = Frame { x: 0., y: 0., w: 1000., h: 800. };
        let offset = |x, y, w, h| pan_to(Camera::default(), Frame { x, y, w, h }, view).offset;
        assert_eq!(offset(100., 100., 400., 300.), [0., 0.]);
        assert_eq!(offset(700., 100., 400., 300.), [-100. - MARGIN, 0.]);
        assert_eq!(offset(-200., 600., 400., 300.), [200. + MARGIN, -100. - MARGIN]);
        let [x, y] = offset(500., 100., 3000., 300.);
        assert!(x < -450. && y == 0., "one that is too wide shows from its left: {x}");
    }

    #[test]
    fn a_jump_within_a_code_tile_goes_back_to_the_rows_it_left() {
        let (mut history, mut camera, mut selection) = (History::default(), Camera::default(), Selection::default());
        selection.select("obj_code");
        let code = CodeJump { id: "obj_code".into(), before: Some((41.5, None)), after: (8., Some(9)) };
        history.code = Some(code);
        history.jump(&mut camera, &mut selection, Camera::default(), "obj_code", true);
        history.jump(&mut camera, &mut selection, Camera::default(), "obj_code", true);
        let back = history.destination(Step::Back, |_| true).unwrap();
        assert_eq!(history.code(back), Some(("obj_code".into(), (41.5, None))));
        let scene = Scene::from_snapshot(serde_json::from_str(r#"{"board":"brd_a","root":"/","revision":1,"objects":[]}"#).unwrap());
        history.apply(back, &mut camera, &mut selection, &scene, [0.; 2]);
        assert!(!history.can_step(Step::Back));
        let forward = history.destination(Step::Forward, |_| true).unwrap();
        assert_eq!(history.code(forward), Some(("obj_code".into(), (8., Some(9)))));
    }

    #[test]
    fn resolves_only_on_open_source_board_and_refuses_ambiguous_or_hidden_targets() {
        let scene = |closed, duplicate| {
            let object = |id, kind, props| json!({"id":id,"type":kind,"frame":{"x":0,"y":0,"w":100,"h":100},"z":0,"rev":1,"props":props});
            let mut objects = vec![
                object("obj_source", "note", json!({})),
                object("obj_dest", "note", json!({"key":"team/dest"})),
                object("obj_hidden", "question", json!({"archived":true})),
            ];
            if duplicate {
                objects.push(object("obj_duplicate", "note", json!({"key":"team/dest"})));
            }
            let snapshot = json!({"board":"brd_here","root":"/repo","revision":1,"closed":closed,"objects":objects});
            Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
        };
        let open = scene(false, false);
        let link = Target::note("easl:key/team%2Fdest").unwrap();
        assert_eq!(link.resolve(&open, "obj_source").unwrap().id, "obj_dest");
        assert!(link.resolve(&open, "obj_gone").is_err());
        assert!(link.resolve(&scene(false, true), "obj_source").is_err());
        assert!(link.resolve(&scene(true, false), "obj_source").is_err());
        for id in ["obj_hidden", "obj_other_board"] {
            assert!(Target::Id(id.into()).resolve(&open, "obj_source").is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn navigation_keys_restore_each_end_of_a_link_jump() {
        use crate::viewer::{Availability, open};
        use gpui::{KeyDownEvent, Keystroke};

        gpui_platform::headless().run(|cx| {
            let window = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                open(crate::Launch {
                    source: crate::Source::Reply(Default::default()),
                    board: Some("brd_links".into()),
                    no_recent: true,
                }, window, cx)
            }).unwrap();
            window.update(cx, |viewer, window, cx| {
                viewer.availability = Availability::Live;
                viewer.scene = Some(Scene::from_snapshot(serde_json::from_str(&json!({
                    "board": "brd_links", "root": "/links", "revision": 1,
                    "objects": [
                        {"id": "obj_source", "type": "note", "rev": 1, "z": 0,
                         "frame": {"x": 0, "y": 0, "w": 100, "h": 100}, "props": {}},
                        {"id": "obj_far", "type": "note", "rev": 1, "z": 1,
                         "frame": {"x": 4000, "y": 0, "w": 4000, "h": 100}, "props": {}}
                    ]
                }).to_string()).unwrap()));
                viewer.selection.select("obj_source");
                viewer.camera.pan([30., 40.]);
                let previous = viewer.camera;
                viewer.open_note_link("obj_source", "easl:object/obj_far", window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_far"));
                assert_ne!(viewer.camera.zoom(), previous.zoom());
                assert_ne!(viewer.camera.offset, previous.offset);
                let landing = viewer.camera;

                viewer.key_down(&KeyDownEvent {
                    native_key_code: None,
                    keystroke: Keystroke::parse("ctrl-[").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                }, window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_source"));
                assert_eq!(viewer.camera.zoom(), previous.zoom());
                assert_eq!(viewer.camera.offset, previous.offset);
                assert!(!viewer.navigation.can_step(Step::Back));
                viewer.camera.pan([120., 50.]);
                viewer.key_down(
                    &KeyDownEvent {
                        native_key_code: None,
                        keystroke: Keystroke::parse("ctrl-]").unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
                assert_eq!(viewer.selection.single(), Some("obj_far"));
                assert_eq!(viewer.camera.offset, landing.offset);
                assert_eq!(viewer.camera.zoom(), landing.zoom());
                assert!(!viewer.navigation.can_step(Step::Forward));
            }).unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[test]
    fn link_reveal_preserves_visible_frames_and_fits_oversized_targets() {
        let camera = Camera::default();
        let viewport = Frame {
            x: 0.,
            y: 0.,
            w: 400.,
            h: 300.,
        };
        let visible = Frame {
            x: 20.,
            y: 20.,
            w: 100.,
            h: 100.,
        };
        let same = reveal(camera, visible, viewport);
        assert_eq!(same.offset, camera.offset);
        assert_eq!(same.zoom(), camera.zoom());
        let oversized = Frame {
            x: -5000.,
            w: 1000.,
            h: 900.,
            ..visible
        };
        let shown = reveal(camera, oversized, viewport).screen_frame(oversized);
        assert!(shown.w <= 360. && shown.h <= 260.);
    }

    #[test]
    fn authored_stop_fits_from_overview_without_enabling_expanded_zoom() {
        let scene = scene(&["obj_stop"]);
        let stop = scene.object("obj_stop").unwrap();
        let viewport = Frame { x: 0., y: 0., w: 400., h: 400. };
        let mut camera = Camera::default();
        camera.set_expanded_zoom(true, [0.; 2]);
        camera.zoom_to(0.25, [0.; 2]);
        let walked = present(camera, &scene, stop, viewport, false).unwrap();
        let slide = present(camera, &scene, stop, viewport, true).unwrap();
        assert_eq!(walked.zoom(), 0.25);
        assert_eq!(slide.zoom(), 1.);
        assert!(slide.expanded_zoom());
        assert_eq!(slide.world([200., 200.]), [50., 50.]);
    }

    #[test]
    fn tall_slide_keeps_its_top_readable() {
        let mut scene = scene(&["obj_tall"]);
        scene.objects[0].frame = Frame { x: 1200., y: 960., w: 300., h: 1500. };
        let viewport = Frame { x: 20., y: 10., w: 400., h: 300. };
        let stop = &scene.objects[0];
        let camera = present(Camera::default(), &scene, stop, viewport, true).unwrap();
        let shown = camera.screen_frame(stop.frame);
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(shown.y, viewport.y + MARGIN);
        assert_eq!(shown.x + shown.w / 2., viewport.x + viewport.w / 2.);
    }

    #[test]
    fn a_stop_from_the_overview_shows_its_body() {
        let mut scene = scene(&["obj_stop"]);
        let viewport = Frame { x: 20., y: 10., w: 400., h: 300. };
        let mut overview = Camera::default();
        overview.zoom_to(0.25, [0.; 2]);
        // All of the wide one fits at 39%, but of the tall one only at 32%, which shows no body.
        for (w, h, zoom, top) in [(300., 800., 1., MARGIN), (900., 200., 352. / 900., 150. - 352. / 9.)] {
            scene.objects[0].frame = Frame { x: 1200., y: 960., w, h };
            let camera = present(overview, &scene, &scene.objects[0], viewport, true).unwrap();
            let shown = camera.screen_frame(scene.objects[0].frame);
            assert!((camera.zoom() - zoom).abs() < 1e-9, "{w} × {h} at {}", camera.zoom());
            assert!((shown.y - viewport.y - top).abs() < 1e-6, "{w} × {h} at {}", shown.y);
        }
    }

    #[test]
    fn terminal_step_frames_its_follow_tile_only_when_both_fit() {
        let snapshot = json!({
            "board": "brd_steps", "root": "/steps", "revision": 1,
            "objects": [
                {"id": "obj_term", "type": "terminal", "rev": 1, "z": 0,
                 "frame": {"x": 2000, "y": 0, "w": 200, "h": 100}, "props": {}},
                {"id": "obj_follow", "type": "code", "rev": 1, "z": 1,
                 "frame": {"x": 2300, "y": 0, "w": 200, "h": 100},
                 "props": {"path": "src/lib.rs", "followOf": "obj_term"}}
            ]
        });
        let mut scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let stop = scene.object("obj_term").unwrap();
        let viewport = Frame { x: 0., y: 0., w: 600., h: 400. };
        let camera = present(Camera::default(), &scene, stop, viewport, false).unwrap();
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(camera.world([300., 200.]), [2250., 50.]);
        let narrow = Frame { w: 400., ..viewport };
        let camera = present(Camera::default(), &scene, stop, narrow, false).unwrap();
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(camera.world([200., 200.]), [2100., 50.]);

        let mut overview = Camera::default();
        overview.zoom_to(0.25, [0.; 2]);
        let camera = present(overview, &scene, stop, viewport, true).unwrap();
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(camera.world([300., 200.]), [2250., 50.]);

        scene.objects[1].frame.x = 3000.;
        let stop = scene.object("obj_term").unwrap();
        let camera = present(overview, &scene, stop, viewport, true).unwrap();
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(camera.world([300., 200.]), [2100., 50.]);
    }

    #[test]
    fn history_restores_multiselection_and_drops_the_forward_branch_on_a_new_jump() {
        let scene = scene(&["obj_a", "obj_b", "obj_c"]);
        let mut history = History::default();
        let mut camera = Camera::default();
        let mut selection = Selection::default();
        selection.replace(["obj_a", "obj_b"].into_iter());
        let mut dest = camera;
        dest.pan([400., 100.]);
        history.jump(&mut camera, &mut selection, dest, "obj_c", true);
        assert_eq!(selection.single(), Some("obj_c"));

        assert!(history.step(Step::Back, &mut camera, &mut selection, &scene, [0.; 2]));
        assert_eq!(camera.offset, [0., 0.]);
        assert_eq!(selection.len(), 2);
        assert!(selection.contains("obj_a") && selection.contains("obj_b"));

        assert!(history.step(Step::Forward, &mut camera, &mut selection, &scene, [0.; 2]));
        assert_eq!(camera.offset, dest.offset);
        assert_eq!(selection.single(), Some("obj_c"));
        assert!(history.step(Step::Back, &mut camera, &mut selection, &scene, [0.; 2]));

        let unchanged = camera;
        history.jump(&mut camera, &mut selection, unchanged, "obj_b", true);
        assert_eq!(selection.single(), Some("obj_b"));
        assert!(!history.step(Step::Forward, &mut camera, &mut selection, &scene, [0.; 2]));
        history.jump(&mut camera, &mut selection, unchanged, "obj_b", true);
        assert!(history.step(Step::Back, &mut camera, &mut selection, &scene, [0.; 2]));
        assert_eq!(selection.len(), 2);
        assert!(!history.can_step(Step::Back));
    }

    #[test]
    fn paste_reveal_navigates_between_both_views_and_leaves_visible_pastes_out_of_history() {
        let scene = scene(&["obj_a", "obj_b", "obj_copy_a", "obj_copy_b"]);
        let mut history = History::default();
        let mut selection = Selection::default();
        selection.replace(["obj_a", "obj_b"].into_iter());
        let before = Camera::default();
        let pasted = ["obj_copy_a".into(), "obj_copy_b".into()];
        history.paste_reveal(before, &selection, before, &pasted);
        assert!(!history.can_step(Step::Back));

        let after = reveal(before, Frame { x: 900., y: 200., w: 800., h: 200. },
            Frame { x: 0., y: 0., w: 500., h: 300. });
        history.paste_reveal(before, &selection, after, &pasted);
        assert!(selection.contains("obj_a") && selection.contains("obj_b"));
        let mut camera = after;
        selection.replace(pasted.iter().map(String::as_str));
        assert!(history.step(Step::Back, &mut camera, &mut selection, &scene, [0.; 2]));
        assert_eq!((camera.offset, camera.zoom()), (before.offset, before.zoom()));
        assert_eq!(selection.len(), 2);
        assert!(selection.contains("obj_a") && selection.contains("obj_b"));
        assert!(!history.can_step(Step::Back));

        assert!(history.step(Step::Forward, &mut camera, &mut selection, &scene, [0.; 2]));
        assert_eq!((camera.offset, camera.zoom()), (after.offset, after.zoom()));
        assert_eq!(selection.len(), 2);
        assert!(selection.contains("obj_copy_a") && selection.contains("obj_copy_b"));
    }

    #[test]
    fn history_does_not_reselect_deleted_tiles_or_reenable_expanded_zoom() {
        let scene = scene(&["obj_a"]);
        let mut history = History::default();
        let mut camera = Camera::default();
        camera.set_expanded_zoom(true, [0.; 2]);
        camera.zoom_to(2., [0.; 2]);
        let mut selection = Selection::default();
        selection.select("obj_a");
        let mut dest = camera;
        dest.pan([400., 100.]);
        history.jump(&mut camera, &mut selection, dest, "obj_deleted", true);
        camera.set_expanded_zoom(false, [0.; 2]);

        assert!(history.step(Step::Back, &mut camera, &mut selection, &scene, [0.; 2]));
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(selection.single(), Some("obj_a"));
        assert!(history.step(Step::Forward, &mut camera, &mut selection, &scene, [0.; 2]));
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(camera.offset, [200., 50.]);
        assert!(!camera.expanded_zoom());
        assert_eq!(selection.len(), 0);
    }

    fn scene(ids: &[&str]) -> Scene {
        Scene::from_snapshot(
            serde_json::from_str(
                &json!({
                    "board": "brd_links", "root": "/links", "revision": 1,
                    "objects": ids.iter().map(|id| json!({
                        "id": id, "type": "note", "rev": 1, "z": 0,
                        "frame": {"x": 0, "y": 0, "w": 100, "h": 100}, "props": {}
                    })).collect::<Vec<_>>()
                })
                .to_string(),
            )
            .unwrap(),
        )
    }
}
