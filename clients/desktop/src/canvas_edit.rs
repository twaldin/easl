use super::Viewer;
use super::changes_actions::{Action, Change, ReviewStep};
use super::changes_tiles::{Shown, Viewed};
use super::close_tiles::Closed;
use super::following::Followers;
use super::note_editor::{Fresh, NoteEditor, Texts, Wrote};
use easl_desktop::{
    Arrow, ArrowEndpoint, BatchEdit, BoardObject, Camera, Drawing, DrawingChange, DrawingStyle,
    Edit, EditAction, EditOutcome, Frame, INK_POINTS, Kind, LatestChange, LatestReplay, Link, QuestionStep, ReviewChange, Scene, ShapeKind, TransportError, write_edits,
};
use gpui::{Keystroke, SharedString};
use std::{
    borrow::Cow,
    collections::{BinaryHeap, HashMap, HashSet, VecDeque, hash_map::RandomState},
    hash::BuildHasher,
    sync::Arc,
};

const DRAG_DISTANCE: f64 = 4.;
// Leave room for the fractional error in GPUI's X11 pointer coordinates.
const LASSO_CLICK_DISTANCE: f64 = 6. + 1. / 256.;
const HANDLE_HIT: f64 = 5.;
const HANDLE_ROOM: f64 = 28.;
const HISTORY_LIMIT: usize = 200;
const REPLAY_LIMIT: usize = 16;
const NEWER_KEPT: &str = "The host kept newer changes. Nothing was replayed.";

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Handle(i8, i8);

impl Handle {
    pub fn points(frame: Frame) -> impl Iterator<Item = (Self, [f64; 2])> {
        const HANDLES: [Handle; 8] = [
            Handle(-1, -1),
            Handle(0, -1),
            Handle(1, -1),
            Handle(-1, 0),
            Handle(1, 0),
            Handle(-1, 1),
            Handle(0, 1),
            Handle(1, 1),
        ];
        HANDLES
            .into_iter()
            .take(if frame.w.min(frame.h) >= HANDLE_ROOM {
                HANDLES.len()
            } else {
                0
            })
            .map(move |handle| {
                let axis = |start, span, edge| start + span * (f64::from(edge) + 1.) / 2.;
                (
                    handle,
                    [
                        axis(frame.x, frame.w, handle.0),
                        axis(frame.y, frame.h, handle.1),
                    ],
                )
            })
    }

    pub fn corner(self) -> bool {
        self.0 != 0 && self.1 != 0
    }

    pub fn at(frame: Frame, [x, y]: [f64; 2]) -> Option<Self> {
        Self::points(frame).find_map(|(handle, [hx, hy])| {
            ((x - hx).abs() <= HANDLE_HIT && (y - hy).abs() <= HANDLE_HIT).then_some(handle)
        })
    }

    fn resize(self, frame: Frame, [dx, dy]: [f64; 2]) -> Frame {
        let axis = |start, span: f64, edge, delta: f64, minimum: f64| {
            let min = span.min(minimum);
            match edge {
                -1 => {
                    let delta = delta.min(span - min);
                    (start + delta, span - delta)
                }
                1 => (start, (span + delta).max(min)),
                _ => (start, span),
            }
        };
        let (x, w) = axis(frame.x, frame.w, self.0, dx, 32.);
        let (y, h) = axis(frame.y, frame.h, self.1, dy, 24.);
        Frame { x, y, w, h }
    }
}

/// A drag translates the object whole. An arrow bound to an object follows its object.
pub(super) fn movable(object: &BoardObject) -> bool {
    object.drawable_frame().is_some()
        && match object.kind {
            Kind::Arrow => object.arrow().is_some_and(Arrow::free),
            _ => true,
        }
}

pub(super) fn resizable(object: &BoardObject) -> bool {
    !matches!(object.kind, Kind::Group | Kind::Arrow) && !object.is_ink() && movable(object)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Selection(HashSet<String>);

impl Selection {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn single(&self) -> Option<&str> {
        (self.len() == 1).then(|| self.0.iter().next().unwrap().as_str())
    }

    pub fn contains(&self, id: &str) -> bool {
        self.0.contains(id)
    }

    pub(super) fn ids(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    pub fn select(&mut self, id: &str) {
        if self.single() != Some(id) {
            self.0.clear();
            self.0.insert(id.to_owned());
        }
    }

    pub fn toggle(&mut self, id: &str) {
        if !self.0.remove(id) {
            self.0.insert(id.to_owned());
        }
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn replace<'a>(&mut self, ids: impl Iterator<Item = &'a str>) {
        self.clear();
        self.0.extend(ids.map(str::to_owned));
    }

    pub(super) fn objects<'a>(&'a self, scene: &'a Scene) -> impl Iterator<Item = &'a BoardObject> {
        scene
            .on_board()
            .filter(|object| !object.archived() && self.contains(&object.id))
    }

    pub(super) fn restore(&mut self, saved: &Self, scene: &Scene) {
        self.replace(
            saved
                .objects(scene)
                .take(saved.len())
                .map(|object| object.id.as_str()),
        );
    }

    pub fn install(&mut self, scene: &Scene) {
        match self.len() {
            0 => {}
            1 => {
                if self.objects(scene).next().is_none() {
                    self.clear();
                }
            }
            len if self.objects(scene).take(len).count() != len => {
                self.0 = self
                    .objects(scene)
                    .map(|object| object.id.clone())
                    .collect();
            }
            _ => {}
        }
    }

    pub fn retain_members(&mut self, members: &[String]) -> bool {
        let before = self.len();
        if let Some(id) = self.single() {
            if !members.iter().any(|member| member == id) {
                self.clear();
            }
        } else if before != 0 {
            let members: HashSet<&str> = members.iter().map(String::as_str).collect();
            self.0.retain(|id| members.contains(id.as_str()));
        }
        self.len() != before
    }

    fn restack(&self, scene: &Scene, front: bool) -> Result<Option<EditAction>, &'static str> {
        if self.len() == 0 {
            return Ok(None);
        }
        let mut groups: Vec<_> = self
            .objects(scene)
            .take(self.len())
            .filter(|object| !object.members().is_empty())
            .collect();
        let mut members = HashSet::new();
        if !groups.is_empty() {
            let by_id: HashMap<_, _> = scene
                .on_board()
                .filter(|object| !object.members().is_empty())
                .map(|group| (group.id.as_str(), group))
                .collect();
            while let Some(group) = groups.pop() {
                for member in group.members() {
                    if members.insert(member.as_str())
                        && !self.contains(member)
                        && let Some(&group) = by_id.get(member.as_str())
                    {
                        groups.push(group);
                    }
                }
            }
        }

        let mut edge = if front { f64::NEG_INFINITY } else { f64::INFINITY };
        let mut objects = Vec::new();
        for object in scene.on_board() {
            edge = if front { edge.max(object.z) } else { edge.min(object.z) };
            if object.kind != Kind::Group
                && !object.archived()
                && (self.contains(&object.id) || members.contains(object.id.as_str()))
            {
                objects.push(object);
            }
        }
        if objects.is_empty() {
            return Ok(None);
        }
        objects.sort_unstable_by(|a, b| {
            let order = a.z.partial_cmp(&b.z).unwrap().then_with(|| a.id.cmp(&b.id));
            if front { order } else { order.reverse() }
        });
        let increment = if front { 1. } else { -1. };
        let mut z = if front { edge.floor() } else { edge.ceil() };
        let mut layers = Vec::with_capacity(objects.len());
        for object in objects {
            let next = z + increment;
            if next == z || next.abs() > (1u64 << 53) as f64 {
                return Err("The board's stacking order has no room in that direction.");
            }
            z = next;
            layers.push((object.id.clone(), object.rev, z as i64));
        }
        // Move the object nearest the edge first so a refused suffix cannot invert the selection.
        layers.reverse();
        Ok(Some(EditAction::Restack(layers)))
    }
}

#[derive(Clone, Copy)]
pub(super) enum Arrange {
    Align { vertical: bool, edge: Edge },
    Distribute { vertical: bool },
}

#[derive(Clone, Copy)]
pub(super) enum Edge {
    Start,
    Middle,
    End,
}

fn group_members(scene: &Scene) -> HashMap<&str, &[String]> {
    scene.on_board().filter(|o| o.kind == Kind::Group)
        .map(|o| (o.id.as_str(), o.members())).collect()
}

fn contained_members<'a>(mut pending: Vec<&'a str>, groups: &HashMap<&str, &'a [String]>) -> HashSet<&'a str> {
    let mut contained = HashSet::new();
    while let Some(id) = pending.pop() {
        if contained.insert(id) && let Some(members) = groups.get(id) {
            pending.extend(members.iter().map(String::as_str));
        }
    }
    contained
}

fn arrange_count(selection: &Selection, scene: &Scene) -> usize {
    // Movable groups are drawn, and the scene orders drawn groups before other objects.
    let mut selected = selection.objects(scene).take(selection.len()).filter(|o| movable(o)).peekable();
    let mut groups = 0;
    let mut pending = Vec::new();
    while selected.peek().is_some_and(|o| o.kind == Kind::Group) {
        groups += 1;
        pending.extend(selected.next().unwrap().members().iter().map(String::as_str));
    }
    if pending.is_empty() {
        return groups.min(3) + selected.take(3usize.saturating_sub(groups)).count();
    }
    let contained = contained_members(pending, &group_members(scene));
    selection.objects(scene)
        .filter(|o| movable(o) && !contained.contains(o.id.as_str()))
        .take(3)
        .count()
}

impl Arrange {
    pub fn minimum(self) -> usize {
        if matches!(self, Self::Distribute { .. }) { 3 } else { 2 }
    }

    fn action(self, selection: &Selection, scene: &Scene) -> Result<Option<EditAction>, &'static str> {
        let mut objects: Vec<_> = selection.objects(scene).filter(|o| movable(o)).collect();
        if objects.len() < self.minimum() {
            return Ok(None);
        }
        if objects.iter().any(|o| o.kind == Kind::Group) {
            let groups = group_members(scene);
            let pending = objects.iter().flat_map(|o| o.members()).map(String::as_str).collect();
            let contained = contained_members(pending, &groups);
            objects.retain(|o| !contained.contains(o.id.as_str()));
            if objects.len() < self.minimum() {
                return Err("Select objects that can move independently.");
            }
            let mut owners = HashMap::new();
            let mut pending = Vec::new();
            for group in objects.iter().filter(|o| o.kind == Kind::Group) {
                pending.extend(group.members().iter().map(String::as_str));
                while let Some(id) = pending.pop() {
                    match owners.entry(id) {
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            entry.insert(group.id.as_str());
                            if let Some(members) = groups.get(id) {
                                pending.extend(members.iter().map(String::as_str));
                            }
                        }
                        std::collections::hash_map::Entry::Occupied(entry)
                            if *entry.get() != group.id =>
                        {
                            return Err("Selected groups share members.");
                        }
                        _ => {}
                    }
                }
            }
        }
        let vertical = match self {
            Self::Align { vertical, .. } | Self::Distribute { vertical } => vertical,
        };
        let axis = |o: &BoardObject| {
            let frame = o.frame;
            if vertical { (frame.y, frame.h) } else { (frame.x, frame.w) }
        };
        let mut moves = Vec::new();
        let mut push = |object: &BoardObject, delta| {
            if delta != 0. {
                let offset = if vertical { [0., delta] } else { [delta, 0.] };
                moves.push((object.id.clone(), offset));
            }
        };
        match self {
            Self::Align { edge, .. } => {
                let (min, max) = objects.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), o| {
                    let (start, span) = axis(o);
                    (min.min(start), max.max(start + span))
                });
                for object in objects {
                    let (start, span) = axis(object);
                    let target = match edge {
                        Edge::Start => min,
                        Edge::Middle => min + (max - min - span) / 2.,
                        Edge::End => max - span,
                    };
                    push(object, target - start);
                }
            }
            Self::Distribute { .. } => {
                objects.sort_unstable_by(|a, b| axis(a).0.total_cmp(&axis(b).0).then_with(|| a.id.cmp(&b.id)));
                let start = axis(objects[0]).0;
                let (end, last_span) = axis(objects[objects.len() - 1]);
                let total_span: f64 = objects.iter().map(|o| axis(o).1).sum();
                let gap = (end + last_span - start - total_span) / (objects.len() - 1) as f64;
                let mut target = start + axis(objects[0]).1 + gap;
                for object in &objects[1..objects.len() - 1] {
                    let (start, span) = axis(object);
                    push(object, target - start);
                    target += span + gap;
                }
            }
        }
        Ok((!moves.is_empty()).then_some(EditAction::Batch { rev: scene.revision, edit: BatchEdit::Arrange { moves } }))
    }
}

impl Viewer {
    pub(super) fn arrange_count(&self) -> usize {
        if self.selection.len() < 2 || self.drawer {
            return 0;
        }
        super::editable(&self.availability, &self.scene).map_or(0, |scene| {
            arrange_count(&self.selection, scene)
        })
    }

    pub(super) fn arrange_selection(&mut self, command: Arrange) {
        if self.selection.len() >= command.minimum() && self.edit_scene().is_some() {
            self.edits.queue(QueuedEdit::Arrange(command, self.selection.clone()));
            self.drain_edits();
        }
    }

    pub(super) fn group_selection(&mut self, command: GroupCommand) {
        if self.edit_scene().is_some() {
            self.edits.queue(QueuedEdit::Group(command, self.selection.clone()));
            self.drain_edits();
        } else {
            self.edits.notice = Some("Board editing is unavailable.".into());
        }
    }

    /// Zooms the content of what is selected, which a tile that has the keyboard always is.
    pub(super) fn zoom_content(&mut self, zoom: ContentZoom) {
        self.end_wheel_zoom();
        if self.edit_scene().is_some() {
            self.edits.queue_zoom(&self.selection, zoom);
            self.drain_edits();
        } else {
            self.edits.notice = Some("Board editing is unavailable.".into());
        }
    }

    pub(super) fn restack_selection(&mut self, front: bool) {
        if self.selection.len() == 0 || self.drag.as_ref().is_some_and(Drag::canvas) {
            return;
        }
        if self.edit_scene().is_some() {
            self.edits.queue(QueuedEdit::Restack(self.selection.clone(), front));
            self.drain_edits();
        } else {
            self.edits.notice = Some("Board editing is unavailable.".into());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GroupCommand {
    Group,
    Ungroup,
}

impl GroupCommand {
    pub fn action(self, selection: &Selection, scene: &Scene) -> Result<GroupEdit, &'static str> {
        let (edit, pending) = match self {
            Self::Group => {
                let members: Vec<_> = selection
                    .objects(scene)
                    .filter(|object| !matches!(object.kind, Kind::Group | Kind::Arrow))
                    .map(|object| object.id.clone())
                    .collect();
                if members.len() < 2 {
                    return Err("Select at least two objects to group.");
                }
                (BatchEdit::Group { members }, PendingAction::Group)
            }
            Self::Ungroup => {
                let Some(group) = selection
                    .single()
                    .and_then(|id| scene.object(id))
                    .filter(|object| object.kind == Kind::Group)
                else {
                    return Err("Select one group to ungroup.");
                };
                (
                    BatchEdit::Delete {
                        ids: vec![group.id.clone()],
                    },
                    PendingAction::Ungroup(Selection(group.members().iter().cloned().collect())),
                )
            }
        };
        Ok(GroupEdit {
            action: EditAction::Batch {
                rev: scene.revision,
                edit,
            },
            pending,
        })
    }
}

pub(super) struct GroupEdit {
    action: EditAction,
    pending: PendingAction,
}

#[derive(Clone, Copy)]
pub(super) struct Pointer {
    start: [f64; 2],
    at: [f64; 2],
    crossed: bool,
}

impl Pointer {
    pub fn new(at: [f64; 2]) -> Self {
        Self {
            start: at,
            at,
            crossed: false,
        }
    }

    pub fn motion(&mut self, at: [f64; 2]) -> bool {
        let moved = self.at != at;
        self.at = at;
        let [dx, dy] = self.delta();
        self.crossed |= dx * dx + dy * dy >= DRAG_DISTANCE * DRAG_DISTANCE;
        self.crossed && moved
    }

    fn delta(&self) -> [f64; 2] {
        [self.at[0] - self.start[0], self.at[1] - self.start[1]]
    }

    pub fn bounds(&self, viewport: Frame) -> Option<Frame> {
        self.crossed.then(|| {
            let clamp = |[x, y]: [f64; 2]| {
                [
                    x.clamp(viewport.x, viewport.x + viewport.w),
                    y.clamp(viewport.y, viewport.y + viewport.h),
                ]
            };
            span([clamp(self.start), clamp(self.at)])
        })
    }

    pub fn clicked(&self) -> bool {
        !self.crossed
    }

    pub fn start(&self) -> [f64; 2] {
        self.start
    }
}

fn span([[x1, y1], [x2, y2]]: [[f64; 2]; 2]) -> Frame {
    Frame {
        x: x1.min(x2),
        y: y1.min(y2),
        w: (x1 - x2).abs(),
        h: (y1 - y2).abs(),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tool {
    #[default]
    Select,
    Move,
    Shape(ShapeTool),
    Arrow,
    Draw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShapeTool {
    Rect,
    Ellipse,
    Text,
}

impl Tool {
    pub fn hint(self) -> Option<&'static str> {
        Some(match self {
            Self::Select => return None,
            Self::Move => "Move · Esc",
            Self::Shape(ShapeTool::Rect) => "Rectangle · Esc",
            Self::Shape(ShapeTool::Ellipse) => "Ellipse · Esc",
            Self::Shape(ShapeTool::Text) => "Text · Esc",
            Self::Arrow => "Arrow · Esc",
            Self::Draw => "Draw · Esc",
        })
    }
}

pub(super) struct DrawGesture {
    pub pointer: Pointer,
    start: DrawStart,
}

enum DrawStart {
    Shape(ShapeTool),
    Arrow(Option<String>),
}

pub(super) enum Draft<'a> {
    Shape(ShapeTool, Frame),
    Arrow {
        path: [[f64; 2]; 2],
        points: [[f64; 2]; 2],
        objects: [Option<&'a BoardObject>; 2],
    },
}

impl DrawGesture {
    pub fn shape(kind: ShapeTool, at: [f64; 2]) -> Self {
        Self {
            pointer: Pointer::new(at),
            start: DrawStart::Shape(kind),
        }
    }

    pub fn arrow(at: [f64; 2], object: Option<&BoardObject>) -> Self {
        Self {
            pointer: Pointer::new(at),
            start: DrawStart::Arrow(object.map(|o| o.id.clone())),
        }
    }

    /// Where an arrow that is drawn ends for now.
    pub fn binds(&self) -> Option<[f64; 2]> {
        matches!(self.start, DrawStart::Arrow(_)).then_some(self.pointer.at)
    }

    pub fn draft<'a>(
        &self,
        camera: Camera,
        scene: &'a Scene,
        end_at: impl FnOnce([f64; 2]) -> Option<&'a BoardObject>,
    ) -> Option<Draft<'a>> {
        let points = [self.pointer.start, self.pointer.at].map(|p| camera.world(p));
        let dragged = !self.pointer.clicked();
        match &self.start {
            DrawStart::Shape(ShapeTool::Text) => {
                let frame = if dragged {
                    let frame = span(points);
                    Frame {
                        w: frame.w.max(32.),
                        h: frame.h.max(32.),
                        ..frame
                    }
                } else {
                    let [x, y] = points[0];
                    Frame {
                        x,
                        y,
                        w: 240.,
                        h: 64.,
                    }
                };
                Some(Draft::Shape(ShapeTool::Text, frame))
            }
            DrawStart::Shape(kind) if dragged => {
                let frame = span(points);
                (frame.w >= 8. && frame.h >= 8.).then_some(Draft::Shape(*kind, frame))
            }
            DrawStart::Arrow(start) if dragged => {
                let from = start
                    .as_deref()
                    .and_then(|id| scene.object(id))
                    .filter(|o| !o.archived());
                let to = end_at(self.pointer.at);
                let objects = [from, to];
                let path = Arrow::draft_path(points, objects);
                (path[0] != path[1]).then_some(Draft::Arrow {
                    path,
                    points,
                    objects,
                })
            }
            _ => None,
        }
    }
}

impl Draft<'_> {
    pub fn frame(&self) -> Frame {
        match self {
            Self::Shape(_, frame) => *frame,
            Self::Arrow { path, .. } => span(*path),
        }
    }

    pub fn action(self, style: DrawingStyle) -> Option<EditAction> {
        let frame = self.frame();
        let drawing = match self {
            Self::Shape(ShapeTool::Rect, _) => Drawing::Rect,
            Self::Shape(ShapeTool::Ellipse, _) => Drawing::Ellipse,
            Self::Shape(ShapeTool::Text, _) => return None,
            Self::Arrow {
                points, objects, ..
            } => {
                let [from, to] = std::array::from_fn(|i| {
                    objects[i].map_or(ArrowEndpoint::Point { point: points[i] }, |o| {
                        ArrowEndpoint::Object {
                            object: o.id.clone(),
                        }
                    })
                });
                Drawing::Arrow { from, to }
            }
        };
        Some(EditAction::CreateDrawing { frame, drawing, style })
    }
}

pub(super) struct Freehand {
    points: Vec<Sample>,
}

struct Sample {
    at: [f64; 2],
    order: usize,
    // Upper bound in screen pixels on the error of the segment ending here.
    incoming_error: f64,
}

#[derive(Clone)]
pub(super) struct SavedStroke {
    frame: Frame,
    points: Arc<[[f64; 2]]>,
    pub style: DrawingStyle,
}

impl SavedStroke {
    pub fn screen_points(&self, camera: Camera) -> impl Iterator<Item = [f64; 2]> + '_ {
        let origin = camera.screen_frame(self.frame);
        let zoom = camera.zoom();
        self.points.iter().map(move |&[x, y]| [origin.x + x * zoom, origin.y + y * zoom])
    }

    fn action(&self) -> EditAction {
        EditAction::CreateDrawing {
            frame: self.frame,
            drawing: Drawing::Stroke(Arc::clone(&self.points)),
            style: self.style,
        }
    }
}

impl Freehand {
    pub fn new(at: [f64; 2]) -> Self {
        Self { points: vec![Sample { at, order: 0, incoming_error: 0. }] }
    }

    pub fn motion(&mut self, at: [f64; 2]) -> bool {
        let last = self.points.last().unwrap();
        if last.at == at {
            return false;
        }
        let order = last.order + 1;
        if self.points.len() == 4 * INK_POINTS {
            simplify(&mut self.points, 2 * INK_POINTS);
        }
        self.points.push(Sample { at, order, incoming_error: 0. });
        true
    }

    pub fn points(&self) -> impl Iterator<Item = [f64; 2]> + '_ {
        self.points.iter().map(|sample| sample.at)
    }

    pub fn stroke(mut self, camera: Camera, style: DrawingStyle) -> SavedStroke {
        simplify(&mut self.points, INK_POINTS);
        let [lo, hi] = point_bounds(self.points().map(|at| camera.world(at))).unwrap();
        let pad = 1.5 / camera.zoom();
        let frame = Frame {
            x: lo[0] - pad,
            y: lo[1] - pad,
            w: hi[0] - lo[0] + 2. * pad,
            h: hi[1] - lo[1] + 2. * pad,
        };
        let points = self.points.into_iter().map(|sample| {
            let [x, y] = camera.world(sample.at);
            [x - frame.x, y - frame.y]
        }).collect();
        SavedStroke { frame, points, style }
    }
}

fn deviation([x, y]: [f64; 2], [ax, ay]: [f64; 2], [bx, by]: [f64; 2]) -> f64 {
    let (dx, dy) = (bx - ax, by - ay);
    let (x, y) = (x - ax, y - ay);
    let length2 = dx * dx + dy * dy;
    let t = if length2 == 0. { 0. } else { ((x * dx + y * dy) / length2).clamp(0., 1.) };
    ((x - t * dx).powi(2) + (y - t * dy).powi(2)).sqrt()
}

// Remove the cheapest shortcut first and only recompute its neighbours: O(n log n) per batch.
fn simplify(points: &mut Vec<Sample>, limit: usize) {
    use std::cmp::Reverse;

    if points.len() <= 2 {
        return;
    }
    const TOLERANCE: f64 = 0.75;
    let last = points.len() - 1;
    let mut links: Vec<_> = (0..=last).map(|i| [i.saturating_sub(1), i + 1]).collect();
    let shortcut = |points: &[Sample], links: &[[usize; 2]], i: usize| {
        let [left, right] = links[i];
        let (a, p, b) = (&points[left], &points[i], &points[right]);
        // Every point on the old segments is at most this bend away from the new segment.
        // Carry the bound through compaction, so old losses don't become cheap to enlarge.
        let error = p.incoming_error.max(b.incoming_error) + deviation(p.at, a.at, b.at);
        // Forced removals with similar errors should compete across the stroke,
        // not exhaust one end or one phase of a regular pattern first.
        let rank = if error <= TOLERANCE { error } else { error.round() };
        let order = (p.order as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        Reverse((rank.to_bits(), b.order - a.order, order, i, [left, right], error.to_bits()))
    };
    let mut pending =
        BinaryHeap::from((1..last).map(|i| shortcut(points, &links, i)).collect::<Vec<_>>());
    let mut kept = points.len();
    while let Some(Reverse((rank, _, _, i, [left, right], error))) = pending.pop() {
        if kept <= limit && f64::from_bits(rank) > TOLERANCE {
            break;
        }
        if links[i] != [left, right] {
            continue;
        }
        links[i] = [usize::MAX; 2];
        links[left][1] = right;
        links[right][0] = left;
        points[right].incoming_error = f64::from_bits(error);
        kept -= 1;
        for neighbour in [left, right] {
            if neighbour != 0 && neighbour != last {
                pending.push(shortcut(points, &links, neighbour));
            }
        }
    }
    let mut links = links.into_iter();
    points.retain(|_| links.next().unwrap()[0] != usize::MAX);
    points.dedup_by(|later, earlier| {
        if later.at != earlier.at { return false; }
        earlier.incoming_error = earlier.incoming_error.max(later.incoming_error);
        earlier.order = later.order;
        true
    });
}

fn point_bounds(mut points: impl Iterator<Item = [f64; 2]>) -> Option<[[f64; 2]; 2]> {
    let first = points.next()?;
    Some(points.fold([first; 2], |[lo, hi], [x, y]| {
        [[lo[0].min(x), lo[1].min(y)], [hi[0].max(x), hi[1].max(y)]]
    }))
}

pub(super) struct Lasso {
    pub path: Freehand,
    pub toggle: bool,
    press: [f64; 2],
    clicked: bool,
}

impl Lasso {
    pub fn new(at: [f64; 2], toggle: bool) -> Self {
        Self { path: Freehand::new(at), toggle, press: at, clicked: true }
    }

    pub fn motion(&mut self, at: [f64; 2], viewport: Frame) -> bool {
        if self.clicked {
            self.clicked = (at[0] - self.press[0]).hypot(at[1] - self.press[1]) <= LASSO_CLICK_DISTANCE;
        }
        self.path.motion(super::clip_point(viewport, at))
    }

    pub fn clicked(&self) -> bool {
        self.clicked
    }
}

pub(super) struct Polygon {
    points: Vec<[f64; 2]>,
    bounds: Frame,
}

impl Polygon {
    pub fn new(points: impl Iterator<Item = [f64; 2]>) -> Option<Self> {
        let mut points: Vec<_> = points.collect();
        points.dedup();
        let bounds = span(point_bounds(points.iter().copied())?);
        (bounds.w.max(bounds.h) >= DRAG_DISTANCE)
            .then_some(Self { points, bounds })
    }

    pub fn slender(&self) -> bool {
        self.bounds.w.min(self.bounds.h) < DRAG_DISTANCE
    }

    fn edges(&self) -> impl Iterator<Item = ([f64; 2], [f64; 2])> + '_ {
        self.points.iter().copied().zip(self.points.iter().copied().cycle().skip(1))
    }

    pub fn contains(&self, p: [f64; 2]) -> bool {
        let mut inside = false;
        for (a, b) in self.edges() {
            if orient(a, b, p) == 0. && between(a, p, b) {
                return true;
            }
            if (a[1] > p[1]) != (b[1] > p[1])
                && p[0] < a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1])
            {
                inside = !inside;
            }
        }
        inside
    }

    pub fn touches(&self, frame: Frame) -> bool {
        if !frames_touch(self.bounds, frame) {
            return false;
        }
        let corners = corners(frame);
        self.points.iter().any(|&p| between(corners[0], p, corners[2]))
            || self.contains(corners[0])
            || self.edges().any(|(a, b)| {
                corners.into_iter().zip(corners.into_iter().cycle().skip(1))
                    .any(|(c, d)| segments_touch(a, b, c, d))
            })
    }

    pub fn encloses(&self, frame: Frame) -> bool {
        corners(frame).into_iter().all(|p| self.contains(p))
    }

    pub fn touches_stroke(&self, points: &[[f32; 2]], frame: Frame, zoom: f64) -> bool {
        if !frames_touch(self.bounds, frame) {
            return false;
        }
        let mut points = points.iter().map(|&[x, y]| {
            [frame.x + f64::from(x) * zoom, frame.y + f64::from(y) * zoom]
        });
        let Some(mut a) = points.next() else { return false };
        if self.contains(a) {
            return true;
        }
        for b in points {
            if frames_touch(self.bounds, span([a, b]))
                && self.edges().any(|(c, d)| segments_touch(a, b, c, d))
            {
                return true;
            }
            a = b;
        }
        false
    }
}

fn corners(frame: Frame) -> [[f64; 2]; 4] {
    let Frame { x, y, w, h } = frame;
    [[x, y], [x + w, y], [x + w, y + h], [x, y + h]]
}

fn frames_touch(a: Frame, b: Frame) -> bool {
    a.x <= b.x + b.w && b.x <= a.x + a.w && a.y <= b.y + b.h && b.y <= a.y + a.h
}

fn between(a: [f64; 2], p: [f64; 2], b: [f64; 2]) -> bool {
    (0..2).all(|i| p[i] >= a[i].min(b[i]) && p[i] <= a[i].max(b[i]))
}

fn orient([ax, ay]: [f64; 2], [bx, by]: [f64; 2], [cx, cy]: [f64; 2]) -> f64 {
    (bx - ax) * (cy - ay) - (by - ay) * (cx - ax)
}

fn segments_touch(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    if !frames_touch(span([a, b]), span([c, d])) {
        return false;
    }
    let (ab_c, ab_d, cd_a, cd_b) = (orient(a, b, c), orient(a, b, d), orient(c, d, a), orient(c, d, b));
    ab_c * ab_d < 0. && cd_a * cd_b < 0.
        || ab_c == 0. && between(a, c, b)
        || ab_d == 0. && between(a, d, b)
        || cd_a == 0. && between(c, a, d)
        || cd_b == 0. && between(c, b, d)
}

/// What a control in a tile's title bar does.
#[derive(Clone, Copy)]
pub(super) enum TitleControl {
    Close,
    Restart,
    Zoom(ContentZoom),
}

pub(super) enum Drag {
    Pan([f64; 2]),
    Object(Gesture),
    /// A control in the title bar of the tile, which moves the tile if the pointer goes on.
    Control(Pointer, String, TitleControl),
    Draw(DrawGesture),
    Click(Pointer, String),
    Marquee(Pointer),
    Ink(Freehand),
    Lasso(Lasso),
    Aim(Aim),
    /// Selects in the text that is typed.
    Text([f64; 2]),
}

impl Drag {
    pub fn press(space: bool, at: [f64; 2], pick: impl FnOnce() -> Option<Self>) -> Option<Self> {
        if space { Some(Self::Pan(at)) } else { pick() }
    }

    pub fn canvas(&self) -> bool {
        !matches!(self, Self::Pan(_))
    }

    pub fn cancel_canvas(drag: &mut Option<Self>) -> Option<[f64; 2]> {
        if drag.as_ref().is_some_and(Self::canvas) {
            match drag.take().unwrap() {
                Self::Object(gesture) => Some(gesture.pointer.at),
                Self::Draw(gesture) => Some(gesture.pointer.at),
                Self::Aim(aim) => Some(aim.pointer.at),
                Self::Click(pointer, ..) | Self::Control(pointer, ..) | Self::Marquee(pointer) => Some(pointer.at),
                Self::Text(at) => Some(at),
                Self::Ink(path) | Self::Lasso(Lasso { path, .. }) => path.points.last().map(|sample| sample.at),
                Self::Pan(_) => unreachable!(),
            }
        } else {
            None
        }
    }
}

/// A drag of an arrow's tail, end 0, or of its head, end 1, to what it is to be bound to.
#[derive(Clone)]
pub(super) struct Aim {
    pub id: String,
    pub rev: u64,
    pub end: usize,
    pub pointer: Pointer,
}

impl Aim {
    pub fn at(&self) -> [f64; 2] {
        self.pointer.at
    }

    pub fn binding(&self, object: Option<&BoardObject>, point: [f64; 2]) -> ArrowEndpoint {
        object.map_or(ArrowEndpoint::Point { point }, |object| ArrowEndpoint::Object { object: object.id.clone() })
    }
}

#[derive(Clone)]
pub(super) struct Gesture {
    id: String,
    rev: u64,
    /// Where the object was before, with the moves that the board does not show yet.
    frame: Frame,
    pointer: Pointer,
    zoom: f64,
    handle: Option<Handle>,
    preview: Option<Preview>,
    batch: Option<(u64, Vec<String>)>,
    along: Box<Along>,
    moves_ink: bool,
    /// It is a group, whose size the host keeps around what is in it.
    whole: bool,
    /// The link ended before the host said whether it has moved the object.
    unsure: bool,
}

/// What goes with the object of a gesture.
#[derive(Clone)]
struct Along {
    board: String,
    opening: Option<String>,
    // Shared descendants of nested groups translate once, as on the host.
    members: HashSet<String>,
    followers: Followers,
}

/// So often an edit is made again on the newer board that the host has.
const TRIES: u8 = 8;

/// The moves that the board does not show yet, from the first to the last: what the host does now, what waits
/// for that, and what is under the pointer.
#[derive(Clone, Copy)]
pub(super) struct Moves<'a> {
    edits: Option<&'a Edits>,
    drag: Option<&'a Gesture>,
}

impl<'a> Moves<'a> {
    fn each(self) -> impl Iterator<Item = &'a Gesture> + Clone {
        let edits = self.edits.into_iter();
        let pending = edits.clone().filter_map(|edits| match &edits.pending.as_ref()?.action {
            PendingAction::Frame(gesture) => Some(gesture),
            _ => None,
        });
        let queued = edits.flat_map(|edits| &edits.queued).filter_map(|(edit, _)| match edit {
            QueuedEdit::Move(gesture) => Some(gesture),
            _ => None,
        });
        pending.chain(queued).chain(self.drag).filter(|gesture| gesture.preview.is_some())
    }

    fn any(self) -> Option<Self> {
        self.each().next().map(|_| self)
    }

    /// Where `object` shows, which is at `frame` on its board.
    pub fn shown(self, object: &BoardObject, frame: Frame) -> Frame {
        self.each().fold(frame, |frame, moved| moved.shown(object, frame))
    }

    /// How far they move `id`, on the board.
    pub(super) fn delta(self, id: &str) -> [f64; 2] {
        self.each().filter(|moved| moved.moves(id)).map(Gesture::delta)
            .fold([0.; 2], |[x, y], [dx, dy]| [x + dx, y + dy])
    }

    pub(super) fn moves(self, id: &str) -> bool {
        self.each().any(|moved| moved.moves(id))
    }

    pub(super) fn affected(self) -> impl Iterator<Item = &'a str> + Clone {
        self.each().flat_map(Gesture::affected)
    }

    pub(super) fn moving_ink(self) -> impl Iterator<Item = &'a str> + Clone {
        self.each().flat_map(Gesture::moving_ink)
    }

    pub(super) fn followers(self) -> Cow<'a, Followers> {
        let mut each = self.each().map(|moved| &moved.along.followers);
        let first = each.next().map_or_else(Cow::default, Cow::Borrowed);
        each.fold(first, |all, more| Cow::Owned(all.into_owned().and(more)))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Preview {
    Frame(Frame),
    Translate([f64; 2]),
}

impl Gesture {
    pub fn new(
        scene: &Scene,
        object: &BoardObject,
        at: [f64; 2],
        zoom: f64,
        handle: Option<Handle>,
    ) -> Self {
        Self::start(scene, object, at, zoom, handle, None)
    }

    pub fn multi(
        scene: &Scene,
        selection: &Selection,
        object: &BoardObject,
        at: [f64; 2],
        zoom: f64,
    ) -> Self {
        Self::start(scene, object, at, zoom, None, Some(selection))
    }

    fn start(
        scene: &Scene,
        object: &BoardObject,
        at: [f64; 2],
        zoom: f64,
        handle: Option<Handle>,
        selection: Option<&Selection>,
    ) -> Self {
        let mut moves_ink = object.is_ink();
        let mut members = HashSet::new();
        let roots = selection
            .into_iter()
            .flat_map(|selection| selection.objects(scene))
            .filter(|object| movable(object));
        let mut groups = Vec::new();
        let batch = if selection.is_some() {
            let ids = roots
                .map(|root| {
                    moves_ink |= root.is_ink();
                    if !root.members().is_empty() {
                        groups.push(root);
                    }
                    if root.id != object.id {
                        members.insert(root.id.clone());
                    }
                    root.id.clone()
                })
                .collect();
            Some((scene.revision, ids))
        } else {
            if !object.members().is_empty() {
                groups.push(object);
            }
            None
        };
        if !groups.is_empty() {
            let by_id: HashMap<_, _> = scene.on_board().map(|o| (o.id.as_str(), o)).collect();
            while let Some(group) = groups.pop() {
                for id in group.members() {
                    if id != &object.id
                        && !members.contains(id)
                        && let Some(member) = by_id.get(id.as_str())
                    {
                        members.insert(id.clone());
                        moves_ink |= member.is_ink();
                        if !member.members().is_empty() {
                            groups.push(member);
                        }
                    }
                }
            }
        }
        let followers = Followers::of(scene, |id| id == object.id || members.contains(id));
        Self {
            id: object.id.clone(),
            rev: object.rev,
            frame: object.frame,
            pointer: Pointer::new(at),
            zoom,
            handle,
            preview: None,
            batch,
            along: Box::new(Along { board: scene.board.clone(), opening: scene.opening.clone(), members, followers }),
            moves_ink,
            whole: object.kind == Kind::Group,
            unsure: false,
        }
    }

    /// Begins where `moves` have put the object, not where the board still has it.
    pub fn after(mut self, moves: Option<Moves<'_>>, object: &BoardObject) -> Self {
        self.frame = moves.map_or(object.frame, |moves| moves.shown(object, object.frame));
        self
    }

    /// Goes on from the board as it is now, after `moves`: what others write to the object meanwhile, as an agent
    /// its status, takes nothing from the pointer. Or says why there is nothing to move any more.
    fn rebase(&mut self, scene: &Scene, moves: Option<Moves<'_>>) -> Result<(), &'static str> {
        if (&scene.board, &scene.opening) != (&self.along.board, &self.along.opening) {
            return Err("Not moved: the board was opened again.");
        }
        let object = scene.object(&self.id).filter(|object| {
            !object.archived() && if self.handle.is_some() { resizable(object) } else { movable(object) }
        });
        let object = object.ok_or(GONE)?;
        if std::mem::take(&mut self.unsure) {
            if self.landed(scene) {
                self.pointer = Pointer::new(self.pointer.at);
            } else if (object.frame.x, object.frame.y) != (self.frame.x, self.frame.y) || self.handle.is_some() && object.frame != self.frame {
                // Someone else moved it too, before or after.
                return Err(UNKNOWN_EDIT);
            }
        }
        let selection = self.batch.take().map(|(_, ids)| Selection(ids.into_iter().collect()));
        let now = Self::start(scene, object, self.pointer.start, self.zoom, self.handle, selection.as_ref()).after(moves, object);
        *self = Self { pointer: self.pointer, unsure: self.unsure, ..now };
        self.preview = self.place();
        Ok(())
    }

    /// Whether the board shows the object where this puts it.
    fn landed(&self, scene: &Scene) -> bool {
        let Some(object) = scene.object(&self.id).filter(|object| !object.archived()) else { return true };
        let near = |a: f64, b: f64| (a - b).abs() < 0.01;
        let (at, to) = (object.frame, self.preview.map_or(self.frame, |preview| match preview {
            Preview::Frame(frame) => frame,
            Preview::Translate(delta) => translated(self.frame, delta),
        }));
        // The host fits a group to what is in it.
        if self.whole {
            return at != self.frame;
        }
        near(at.x, to.x) && near(at.y, to.y) && (self.handle.is_none() || near(at.w, to.w) && near(at.h, to.h))
    }

    /// How far it moves the objects that it moves, on the board.
    fn delta(&self) -> [f64; 2] {
        match self.preview {
            Some(Preview::Frame(frame)) => [frame.x - self.frame.x, frame.y - self.frame.y],
            Some(Preview::Translate(delta)) => delta,
            None => [0.; 2],
        }
    }

    pub fn motion(&mut self, at: [f64; 2]) -> bool {
        if !self.pointer.motion(at) {
            return false;
        }
        let old = self.preview;
        self.preview = self.place();
        old != self.preview
    }

    /// Where the pointer has it.
    fn place(&self) -> Option<Preview> {
        if self.pointer.clicked() {
            return None;
        }
        let delta = self.pointer.delta().map(|distance| distance / self.zoom);
        if self.batch.is_some() {
            return (delta != [0., 0.]).then_some(Preview::Translate(delta));
        }
        let frame = self.handle.map_or_else(
            || translated(self.frame, delta),
            |handle| handle.resize(self.frame, delta),
        );
        (frame != self.frame).then_some(Preview::Frame(frame))
    }

    /// The pointer has not moved it.
    pub fn still(&self) -> bool {
        self.pointer.clicked()
    }

    pub fn clicked(&self) -> Option<&str> {
        (self.batch.is_some() && self.pointer.clicked()).then_some(self.id.as_str())
    }

    fn affected(&self) -> impl Iterator<Item = &str> + Clone {
        std::iter::once(self.id.as_str()).chain(self.along.members.iter().map(String::as_str))
    }

    fn moving_ink(&self) -> impl Iterator<Item = &str> + Clone {
        self.moves_ink.then(|| self.affected()).into_iter().flatten()
    }

    fn moves(&self, id: &str) -> bool {
        self.id == id || self.along.members.contains(id)
    }

    /// Where `object` shows on its board `frame` while the gesture previews: moved with it, as
    /// the host moves it, unless it is an arrow bound to an object, which the host routes again
    /// once its ends have moved.
    pub fn shown(&self, object: &BoardObject, frame: Frame) -> Frame {
        let Some(preview) = self.preview else {
            return frame;
        };
        if !self.moves(&object.id)
            || object.arrow().is_some_and(|arrow| !arrow.free())
        {
            return frame;
        }
        match preview {
            Preview::Frame(preview) if self.id == object.id => preview,
            Preview::Frame(preview) => {
                translated(frame, [preview.x - self.frame.x, preview.y - self.frame.y])
            }
            Preview::Translate(delta) => translated(frame, delta),
        }
    }

    /// It alone, if it moves something.
    pub fn preview(&self) -> Option<Moves<'_>> {
        Moves { edits: None, drag: Some(self) }.any()
    }
}

/// Takes the undo out of `after` that was for the edit before all of that, which is gone.
fn drop_its_undo(after: &mut VecDeque<(QueuedEdit, u64)>) {
    let mut others = 0;
    let at = after.iter().position(|(edit, _)| match edit {
        QueuedEdit::Change(_) => false,
        QueuedEdit::Replay(_) if others == 0 => true,
        QueuedEdit::Replay(_) => {
            others -= 1;
            false
        }
        _ => {
            others += 1;
            false
        }
    });
    if let Some(at) = at {
        after.remove(at);
    }
}

/// Where `action` makes tiles.
fn tiles_of(action: &EditAction) -> Vec<Frame> {
    match action {
        EditAction::CreateTerminal { frame, .. } | EditAction::RunTerminal { frame, .. } | EditAction::CreateBrowser { frame, .. }
        | EditAction::CreateChanges { frame, .. } | EditAction::CreateCode { frame, .. } | EditAction::CreateNote { frame, .. } => vec![*frame],
        EditAction::Batch { edit: BatchEdit::Paste { objects, .. }, .. } => objects.iter().map(|object| object.frame).collect(),
        _ => Vec::new(),
    }
}

fn translated(frame: Frame, [dx, dy]: [f64; 2]) -> Frame {
    Frame {
        x: frame.x + dx,
        y: frame.y + dy,
        ..frame
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Replay {
    Undo,
    Redo,
}

impl Replay {
    pub fn shortcut(key: &Keystroke) -> Option<Self> {
        let m = key.modifiers;
        if m.alt || m.function || m.control == m.platform {
            return None;
        }
        match (key.key.as_str(), m.shift) {
            ("z", false) => Some(Self::Undo),
            ("z", true) => Some(Self::Redo),
            ("y", false) if m.control => Some(Self::Redo),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Edits {
    viewer: String,
    next: u64,
    /// Only what the host does not know of, git's and a text let go, if it keeps the board's history.
    undo: VecDeque<u64>,
    redo: Vec<u64>,
    /// The host keeps the board's history: its latest change is undone, whoever made it.
    shared: bool,
    /// The board's revision, and what it was as each step of `undo` and `redo` was made.
    revision: u64,
    made_at: HashMap<u64, u64>,
    /// The host has no change to replay before this window's own step.
    own_next: bool,
    /// The terminals that the next replay may end, and the revision of the change that ends them.
    ends: Option<(u64, Vec<String>)>,
    /// Keep the confirmed part of an interrupted restack until the next snapshot names its opening.
    resume_restack: Option<(String, String)>,
    pending: Option<Pending>,
    /// Where the host makes a tile now.
    making: Vec<Frame>,
    queued: VecDeque<(QueuedEdit, u64)>,
    // API v2 accepts prop updates only in ordinary batches, not viewer-scoped history.
    styles: HashMap<u64, Vec<StyleTarget>>,
    // Git's, not the host's, so they outlive the connection and the board's opening.
    reviews: HashMap<u64, Reviewed>,
    reviewing: bool,
    /// What git changes now, and what it has changed that its tile does not show yet.
    change: Option<Arc<Change>>,
    changed: Vec<Arc<Change>>,
    review_replay: Option<ReviewReplay>,
    /// The reviews that the undo or redo first in the queue goes past, refused in the same press.
    passed: Vec<u64>,
    /// What is typed on the board, and what of it the host does not have yet.
    pub(super) texts: Texts,
    pub(super) stroke_failure: u64,
    /// Its value at the last press on the board.
    pub(super) stroke_pressed: u64,
    /// How often the edit first in the queue was refused as made on an older board than the host has.
    refused: u8,
    pub stroke_notice: Option<SharedString>,
    pub notice: Option<SharedString>,
}

const UNKNOWN_EDIT: &str = "Pending edit outcome unknown.";
const UNSENT_EDITS: &str = "Queued edits not saved.";
/// What a move says whose object somebody else has deleted.
pub(super) const GONE: &str = "It is no longer on the board.";

struct Reviewed {
    step: Arc<ReviewStep>,
    /// Its undo or redo was refused, which the user has been told once.
    refused: bool,
}

/// A Stage, Unstage or Discard to take back or repeat.
pub(super) struct ReviewReplay {
    step: u64,
    passed: Vec<u64>,
    pub direction: Replay,
    pub review: Arc<ReviewStep>,
}

struct Pending {
    step: u64,
    stroke_failure: u64,
    action: PendingAction,
    /// The board that it was made on, and what to make again on a newer one if the host has that already.
    on: u64,
    again: Option<QueuedEdit>,
}

#[derive(Clone)]
enum QueuedEdit {
    Move(Gesture),
    Aim(Aim, ArrowEndpoint),
    Author(EditAction),
    Arrange(Arrange, Selection),
    Group(GroupCommand, Selection),
    Restack(Selection, bool),
    Close(Vec<String>, Closed),
    Ink(SavedStroke),
    Style(Selection, DrawingChange),
    Zoom(Selection, ContentZoom),
    Review { tile: String, change: ReviewChange },
    /// A page goes on on another machine, unless it is no longer the one that it was.
    Draws { was: Box<BoardObject>, change: ReviewChange },
    /// The terminal starts to follow its files, or stops.
    Follow(String, bool),
    /// Git's, which does one at a time.
    Change(Arc<Change>),
    Replay(Replay),
}

impl QueuedEdit {
    /// What to keep of an edit that names the revision of what it changes.
    fn again(&self) -> Option<Self> {
        let names = match self {
            Self::Author(action) => matches!(action, EditAction::Batch { .. }),
            // The gesture is kept with what waits for the host.
            Self::Move(_) | Self::Ink(_) | Self::Change(_) | Self::Replay(_) => false,
            _ => true,
        };
        names.then(|| self.clone())
    }
}

struct StyleTarget {
    id: String,
    before: DrawingChange,
    after: DrawingChange,
}

/// Zoom Content In, Out, or to a level in thousandths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContentZoom {
    In,
    Out,
    To(u32),
}

impl ContentZoom {
    /// The levels that In and Out step through, in thousandths: a browser's, and the most there is.
    const LEVELS: [u32; 18] = [250, 330, 500, 670, 750, 800, 900, 1000, 1100, 1250, 1500, 1750, 2000, 2500, 3000, 4000, 5000, 8000];

    /// The level it takes `level` to, if that is another one.
    pub fn step(self, level: u32) -> Option<u32> {
        match self {
            Self::In => Self::LEVELS.into_iter().find(|&next| next > level),
            Self::Out => Self::LEVELS.into_iter().rev().find(|&next| next < level),
            Self::To(next) => (next != level).then_some(next),
        }
    }

    /// The level of `object` on the board, if it has one.
    pub fn level(object: &BoardObject) -> Option<u32> {
        object.board_level().map(|level| (level * 1000.).round() as u32)
    }

    /// What it changes of `object`, and from what.
    fn change(self, object: &BoardObject) -> Option<(DrawingChange, DrawingChange)> {
        let level = Self::level(object)?;
        let next = self.step(level)?;
        if object.kind != Kind::Shape {
            return Some((DrawingChange::Zoom(level), DrawingChange::Zoom(next)));
        }
        let [frame, grown] = object.frames_at(f64::from(next) / 1000.);
        Some((DrawingChange::TextSize(level, frame), DrawingChange::TextSize(next, grown)))
    }
}

fn current_style(object: &BoardObject, change: DrawingChange) -> Option<DrawingChange> {
    match change {
        DrawingChange::Zoom(_) => ContentZoom::level(object).map(DrawingChange::Zoom),
        DrawingChange::TextSize(..) => ContentZoom::level(object)
            .map(|size| DrawingChange::TextSize(size, object.frames_at(f64::from(size) / 1000.)[0])),
        DrawingChange::Color(_) => object.shape().map(|shape| shape.color)
            .or_else(|| object.arrow().map(|arrow| arrow.color)).map(DrawingChange::Color),
        DrawingChange::Fill(_) => object.shape()
            .filter(|shape| matches!(shape.kind, ShapeKind::Rect | ShapeKind::Ellipse))
            .map(|shape| DrawingChange::Fill(shape.fill)),
    }
}

enum PendingAction {
    Frame(Gesture),
    /// What was typed ([`Texts`]), which says itself what came of it.
    Text,
    Terminal,
    /// The terminal of Edit Here.
    Editor,
    Browser,
    Changes,
    Code { go_to: bool },
    Arrange,
    Aim,
    Drawing,
    Ink(SavedStroke),
    Style(Vec<StyleTarget>),
    StyleReplay { direction: Replay, skipped: Vec<usize> },
    /// Tiles go, `rest` of them in writes of their own once the first has landed.
    Close { rest: Vec<String>, begun: bool, after: Closed },
    FollowFiles { enabled: bool, terminal: String },
    FollowCleanup,
    Review { tile: String, change: ReviewChange },
    Group,
    Paste { notice: String, group: Option<String> },
    Ungroup(Selection),
    Restack { board: String, opening: String, front: bool },
    Replay(Replay),
    /// `agreed`: only the change that the user was asked about.
    Latest { direction: Replay, agreed: bool },
}

/// Selection and editor effects of an edit's verdict.
#[derive(Debug, PartialEq)]
pub(super) enum Finished {
    /// A frame, a deletion, or a replay, which only the notice reports.
    Edit,
    Grouped(String),
    Pasted { ids: Vec<String>, group: Option<String>, bounds: Frame, first: Frame },
    Terminal(String),
    Editor(String),
    Drawn(String),
    Browser(String),
    Changes(String),
    Code(String),
    GoToCode(CodeCreation),
    Ungrouped(Selection),
    Closed(Closed),
    /// What was typed made this object.
    Typed(String),
    /// Nothing yet: the change to replay ends these terminals.
    Ends { direction: Replay, at: u64, terminals: Vec<String> },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CodeCreation {
    Created(String),
    Conflict,
    Refused,
}

impl Edits {
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// The host still makes a new terminal.
    pub fn making_terminal(&self) -> bool {
        matches!(self.pending, Some(Pending { action: PendingAction::Terminal, .. }))
            || self.queued.iter().any(|(edit, _)| matches!(edit, QueuedEdit::Author(EditAction::CreateTerminal { .. })))
    }

    pub fn warn_stroke(&mut self, notice: impl Into<SharedString>) {
        self.stroke_failure += 1;
        self.stroke_notice = Some(notice.into());
    }

    pub fn unknown_outcome(&self) -> Option<&SharedString> {
        self.notice.as_ref().filter(|notice| notice.ends_with(UNKNOWN_EDIT))
    }

    /// What the user has to hear also of a board that no longer shows.
    pub fn lost_work(&self) -> Option<&SharedString> {
        self.notice.as_ref().filter(|notice| notice.ends_with(UNKNOWN_EDIT) || notice.ends_with(UNSENT_EDITS))
    }

    pub fn footer_notice(&self) -> Option<SharedString> {
        let stroke = self.stroke_notice.as_ref()?;
        Some(match self.unknown_outcome() {
            Some(_) => format!("{UNKNOWN_EDIT} · {stroke}").into(),
            None => stroke.clone(),
        })
    }

    /// The link is gone, or another takes its place. The moves stay for the board when it comes back.
    pub fn pause(&mut self, reason: &str) {
        let mut moves = Vec::new();
        if let Some(Pending { action: PendingAction::Frame(_), .. }) = &self.pending
            && let Some(Pending { action: PendingAction::Frame(mut gesture), stroke_failure, .. }) = self.pending.take()
        {
            gesture.unsure = true;
            moves.push((QueuedEdit::Move(gesture), stroke_failure));
        }
        let (waiting, rest): (VecDeque<_>, _) = std::mem::take(&mut self.queued).into_iter().partition(|(edit, _)| matches!(edit, QueuedEdit::Move(_)));
        self.queued = rest;
        moves.extend(waiting);
        self.reset(reason);
        self.queued.extend(moves);
    }

    pub fn reset(&mut self, reason: &str) {
        let pending = self.pending.take();
        if self.queued.iter().any(|(edit, _)| matches!(edit, QueuedEdit::Ink(_))) {
            self.warn_stroke("Queued strokes not saved.");
        } else if matches!(pending, Some(Pending { action: PendingAction::Ink(_), .. })) {
            self.warn_stroke("Stroke save unconfirmed.");
        }
        self.texts.lost();
        if pending.is_some_and(|pending| !matches!(pending.action, PendingAction::Ink(_) | PendingAction::Text)) {
            self.notice = Some(format!("{reason}. {UNKNOWN_EDIT}").into());
        } else if self.queued.iter().any(|(edit, _)| !matches!(edit, QueuedEdit::Change(_) | QueuedEdit::Ink(_) | QueuedEdit::Replay(_))) {
            self.notice = Some(format!("{reason}. {UNSENT_EDITS}").into());
        }
        self.queued.retain(|(edit, _)| matches!(edit, QueuedEdit::Change(_)));
        self.changed.clear();
        self.passed.clear();
        self.own_next = false;
        self.ends = None;
        self.refused = 0;
        if self.resume_restack.is_some() {
            return;
        }
        // A host with the board's history knows this window's changes by its name, also later.
        if !self.shared {
            self.viewer.clear();
        }
        self.undo.retain(|step| self.reviews.contains_key(step) || self.texts.let_go.contains_key(step));
        self.redo.retain(|step| self.reviews.contains_key(step));
        self.styles.clear();
        // A redo that git still runs keeps its number.
        if !self.shared && self.reviews.is_empty() && !self.reviewing && self.texts.let_go.is_empty() {
            self.next = 0;
        }
    }

    /// Stage, Unstage, Discard, or the undo of one runs. Board edits do not wait for it.
    pub fn reviewing(&self) -> bool {
        self.reviewing
    }

    pub fn begin_review(&mut self) {
        self.reviewing = true;
        self.notice = None;
    }

    /// Has git do `change` once it has done those before it.
    pub fn queue_change(&mut self, change: Change) {
        self.queued.push_back((QueuedEdit::Change(Arc::new(change)), self.stroke_failure));
    }

    /// The change that git does now, if it is free and no undo or redo is before that.
    pub fn next_change(&mut self) -> Option<Arc<Change>> {
        if self.reviewing {
            return None;
        }
        let at = self.queued.iter().position(|(edit, _)| matches!(edit, QueuedEdit::Change(_) | QueuedEdit::Replay(_)))?;
        let QueuedEdit::Change(change) = &self.queued[at].0 else { return None };
        let change = change.clone();
        self.queued.remove(at);
        self.reviewing = true;
        self.change = Some(change.clone());
        Some(change)
    }

    fn queued_changes(&self) -> impl Iterator<Item = &Arc<Change>> {
        self.queued.iter().filter_map(|(edit, _)| match edit {
            QueuedEdit::Change(change) => Some(change),
            _ => None,
        })
    }

    pub fn changes_wait(&self) -> bool {
        self.queued_changes().next().is_some()
    }

    /// The changes that wait, for a viewer that ends.
    pub fn take_changes(&mut self) -> Vec<Arc<Change>> {
        let changes = self.queued_changes().cloned().collect();
        self.queued.clear();
        changes
    }

    /// The files and hunks of the diff `shown` of `tile` that git changes or is yet to, and how.
    pub fn changing(&self, tile: &str, shown: &Shown) -> impl Iterator<Item = ((usize, Option<usize>), Action)> {
        self.changed.iter().chain(&self.change).chain(self.queued_changes())
            .filter_map(move |change| Some((change.place(tile, shown)?, change.action)))
    }

    /// The tile was read again, and shows what git has changed. Whether it had yet to.
    pub fn shows_changes(&mut self, tile: &str) -> bool {
        let before = self.changed.len();
        self.changed.retain(|change| change.tile() != tile);
        self.changed.len() < before
    }

    pub fn take_review_replay(&mut self) -> Option<ReviewReplay> {
        self.review_replay.take()
    }

    /// Nothing was asked of git after all.
    pub fn cancel_review(&mut self) {
        self.reviewing = false;
    }

    /// What git did, unless it refused. A refused undo or redo stays. Refused the second time, it lets the
    /// same press go on to the next step.
    pub fn finish_review(&mut self, replay: Option<ReviewReplay>, done: Option<ReviewStep>) {
        self.reviewing = false;
        self.changed.extend(self.change.take().filter(|_| done.is_some()));
        let done = done.map(|step| Reviewed { step: Arc::new(step), refused: false });
        let Some(ReviewReplay { step, mut passed, direction, .. }) = replay else {
            if let Some(review) = done {
                self.next += 1;
                self.reviews.insert(self.next, review);
                self.landed(self.next);
            }
            return;
        };
        let Some(review) = done else {
            if let Some(old) = self.reviews.get_mut(&step)
                && std::mem::replace(&mut old.refused, true)
            {
                passed.push(step);
                self.passed = passed;
                self.queued.push_front((QueuedEdit::Replay(direction), self.stroke_failure));
            }
            return;
        };
        // An edit that landed meanwhile forgot the step with the other redos.
        self.reviews.insert(step, review);
        self.next = self.next.max(step);
        self.undo.retain(|&local| local != step);
        self.redo.retain(|&local| local != step);
        match direction {
            Replay::Undo => self.redo.push(step),
            Replay::Redo => self.push_undo(step),
        }
    }

    /// Takes the reviews of `parked`, whose board keeps only the strokes it still sends.
    pub fn keep_reviews(&mut self, parked: &mut Self) {
        let kept = |step: &u64| parked.reviews.contains_key(step);
        self.undo = parked.undo.iter().copied().filter(kept).collect();
        self.redo = parked.redo.iter().copied().filter(kept).collect();
        self.reviews = std::mem::take(&mut parked.reviews);
        self.made_at = std::mem::take(&mut parked.made_at);
        if parked.shared {
            (self.shared, self.viewer) = (true, parked.viewer.clone());
        }
        self.reviewing = std::mem::take(&mut parked.reviewing);
        self.review_replay = parked.review_replay.take();
        self.change = parked.change.take();
        let queued = std::mem::take(&mut parked.queued).into_iter();
        (self.queued, parked.queued) = queued.partition(|(edit, _)| matches!(edit, QueuedEdit::Change(_)));
        self.next = parked.next;
    }

    /// Has the steps go on after those of `other`, which this window made too.
    pub fn count_from(&mut self, other: &Self) {
        self.next = self.next.max(other.next);
    }

    /// The moves that the board does not show yet.
    pub fn preview(&self) -> Option<Moves<'_>> {
        self.preview_with(None)
    }

    /// Those, and the one of `drag`.
    pub fn preview_with<'a>(&'a self, drag: Option<&'a Drag>) -> Option<Moves<'a>> {
        let drag = drag.and_then(|drag| match drag {
            Drag::Object(gesture) => Some(gesture),
            _ => None,
        });
        Moves { edits: Some(self), drag }.any()
    }

    /// `drag` goes on from the board as it is now in `scene`. Returns whether what it moves is still there.
    pub fn rebase(&self, drag: &mut Drag, scene: &Scene) -> Result<(), &'static str> {
        match drag {
            Drag::Object(gesture) => gesture.rebase(scene, self.preview()),
            _ => Ok(()),
        }
    }

    /// The host moves it once it has done what is before.
    pub fn queue_move(&mut self, gesture: Gesture) {
        if gesture.preview.is_some() {
            self.queue(QueuedEdit::Move(gesture));
        }
    }

    pub fn queue_aim(&mut self, aim: Aim, to: ArrowEndpoint) {
        self.queue(QueuedEdit::Aim(aim, to));
    }

    pub fn queue_author(&mut self, action: EditAction) {
        self.queue(QueuedEdit::Author(action));
    }

    pub fn queue_follow(&mut self, terminal: String, enabled: bool) {
        self.queue(QueuedEdit::Follow(terminal, enabled));
    }

    pub fn queue_close(&mut self, ids: Vec<String>, after: Closed) {
        self.queue(QueuedEdit::Close(ids, after));
    }

    fn queue(&mut self, edit: QueuedEdit) {
        self.queued.push_back((edit, self.stroke_failure));
    }

    fn refuse(&mut self, notice: &'static str) -> Option<Edit> {
        self.notice = Some(notice.into());
        None
    }

    /// Whether something waits for the host that is not git's.
    pub fn waiting(&self) -> bool {
        self.queued.iter().any(|(edit, _)| !matches!(edit, QueuedEdit::Change(_)))
    }

    /// Where the tiles go that the host is still to make.
    pub fn awaited(&self) -> impl Iterator<Item = Frame> {
        self.making.iter().copied().chain(self.queued.iter().flat_map(|(edit, _)| match edit {
            QueuedEdit::Author(action) => tiles_of(action),
            _ => Vec::new(),
        }))
    }

    /// Goes over the moves that wait, on the board as it is now in `scene`.
    fn rebase_queue(&mut self, scene: &Scene) {
        if !self.queued.iter().any(|(edit, _)| matches!(edit, QueuedEdit::Move(_))) {
            return;
        }
        let mut rest = std::mem::take(&mut self.queued);
        while let Some((mut edit, failure)) = rest.pop_front() {
            if let QueuedEdit::Move(gesture) = &mut edit
                && let Err(notice) = gesture.rebase(scene, self.preview())
            {
                self.notice = Some(notice.into());
                drop_its_undo(&mut rest);
                continue;
            }
            self.queued.push_back((edit, failure));
        }
    }

    pub fn install(&mut self, scene: &Scene) {
        (self.shared, self.revision) = (scene.shared_undo, scene.revision);
        if let Some((board, opening)) = self.resume_restack.take()
            && (scene.closed || scene.board != board || scene.opening.as_deref() != Some(opening.as_str()))
        {
            self.reset("Board opening changed");
        }
        if let Some(Pending {
            action: PendingAction::Frame(gesture),
            ..
        }) = &mut self.pending
            && gesture.preview.is_some()
            && gesture.landed(scene)
        {
            gesture.preview = None;
        }
        self.rebase_queue(scene);
        self.texts.observe(scene);
    }

    /// What was typed is left: it is a step of its own from now on, and goes to the host once that
    /// takes it.
    pub fn leave_text(&mut self, mut editor: NoteEditor) {
        if editor.step.is_none() {
            self.next += 1;
            editor.step = Some(self.next);
        }
        self.texts.left.push(editor);
    }

    /// Their version of a text stays, and undo brings back `editor` with what was typed.
    pub fn let_go_text(&mut self, editor: NoteEditor) {
        self.next += 1;
        self.texts.let_go.insert(self.next, editor);
        self.landed(self.next);
    }

    /// Makes the note that is typed, which so is a tile from the start.
    pub fn make_text(&mut self, epoch: u64) -> Option<Edit> {
        if self.busy() {
            return None;
        }
        self.next += 1;
        let step = self.next;
        let editor = self.texts.open.as_mut()?;
        editor.step = Some(step);
        let action = editor.creation();
        editor.sending(step);
        Some(self.request(epoch, step, action, PendingAction::Text))
    }

    /// The first text that was typed and left, and that the host takes now.
    fn next_text(&mut self, scene: &Scene) -> Option<Edit> {
        let (editor, action) = self.texts.next(scene)?;
        let step = *editor.step.get_or_insert_with(|| {
            self.next += 1;
            self.next
        });
        editor.sending(step);
        Some(self.request(scene.epoch, step, action, PendingAction::Text))
    }

    /// The writes of what was left, each a step of this window's, as it or its tab is about to go.
    pub fn last_texts(&mut self, scene: &Scene) -> Vec<Edit> {
        self.name_viewer();
        self.texts.last().into_iter().map(|action| {
            self.next += 1;
            Edit { epoch: scene.epoch, viewer: self.viewer.clone(), step: self.next, action }
        }).collect()
    }

    /// Writes them on a link of its own.
    pub fn write_last(&mut self, link: Link, scene: &Scene) -> Option<impl Future<Output = ()> + Send + use<>> {
        let edits = self.last_texts(scene);
        let opening = scene.opening.clone()?;
        (!edits.is_empty()).then(|| write_edits(link, scene.board.clone(), opening, edits))
    }

    fn name_viewer(&mut self) {
        if self.viewer.is_empty() {
            self.viewer = format!("vw_{:016x}", RandomState::new().hash_one(()));
        }
    }

    /// The step that an answer, or a question's dismissal, is of this viewer's history once it lands.
    pub fn question_step(&mut self) -> QuestionStep {
        self.name_viewer();
        self.next += 1;
        QuestionStep { viewer: self.viewer.clone(), step: self.next }
    }

    /// The host took `step`, which Undo takes back unless the history began anew since.
    pub fn question_landed(&mut self, step: &QuestionStep) {
        if self.viewer == step.viewer {
            self.landed(step.step);
        }
    }

    fn request(
        &mut self,
        epoch: u64,
        step: u64,
        action: EditAction,
        pending: PendingAction,
    ) -> Edit {
        self.name_viewer();
        self.making = tiles_of(&action);
        self.pending = Some(Pending {
            step,
            action: pending,
            stroke_failure: self.stroke_failure,
            on: self.revision,
            again: None,
        });
        self.texts.fresh = Fresh::of(step, &action);
        self.notice = None;
        Edit {
            epoch,
            viewer: self.viewer.clone(),
            step,
            action,
        }
    }

    pub fn frame(&mut self, epoch: u64, gesture: Gesture) -> Option<Edit> {
        let action = match gesture.preview? {
            Preview::Frame(frame) => EditAction::Frame {
                id: gesture.id.clone(),
                rev: gesture.whole.then_some(gesture.rev),
                frame,
                from: gesture.frame,
            },
            Preview::Translate([dx, dy]) => {
                let (rev, ids) = gesture.batch.as_ref().unwrap();
                EditAction::Batch {
                    rev: *rev,
                    edit: BatchEdit::Move {
                        ids: ids.clone(),
                        dx,
                        dy,
                    },
                }
            }
        };
        self.next += 1;
        Some(self.request(epoch, self.next, action, PendingAction::Frame(gesture)))
    }

    /// Binds the end of the arrow of `aim` `to` something else.
    pub fn aim(&mut self, epoch: u64, aim: Aim, to: ArrowEndpoint) -> Edit {
        self.next += 1;
        let action = EditAction::Aim { id: aim.id, rev: aim.rev, end: ["from", "to"][aim.end], to };
        self.request(epoch, self.next, action, PendingAction::Aim)
    }

    /// Deletes `ids` in one step. The host takes several at once, but each terminal alone.
    pub fn close(&mut self, scene: &Scene, mut ids: Vec<String>, after: Closed) -> Option<Edit> {
        ids.retain(|id| scene.object(id).is_some());
        self.texts.forget(&ids);
        let (mut rest, mut together): (Vec<_>, Vec<_>) = ids.into_iter().partition(|id| scene.terminal(id).is_some());
        let action = if together.len() > 1 {
            EditAction::Batch { rev: scene.revision, edit: BatchEdit::Delete { ids: together } }
        } else {
            EditAction::Delete { id: together.pop().or_else(|| rest.pop())? }
        };
        self.next += 1;
        Some(self.request(scene.epoch, self.next, action, PendingAction::Close { rest, begun: false, after }))
    }

    /// The next write of a close that is under way, in the step that the first one began.
    pub fn close_next(&mut self, scene: &Scene) -> Option<Edit> {
        let Pending { step, action: PendingAction::Close { rest, begun, .. }, .. } = self.pending.as_mut()? else {
            return None;
        };
        *begun = true;
        let id = std::iter::from_fn(|| rest.pop()).find(|id| scene.object(id).is_some())?;
        let step = *step;
        let action = self.pending.take()?.action;
        Some(self.request(scene.epoch, step, EditAction::Delete { id }, action))
    }

    /// A new object, or what else is a step of its own.
    pub fn author(&mut self, epoch: u64, action: EditAction) -> Edit {
        self.next += 1;
        let pending = match action {
            EditAction::CreateTerminal { .. } => PendingAction::Terminal,
            EditAction::RunTerminal { .. } => PendingAction::Editor,
            EditAction::CreateDrawing {
                drawing: Drawing::Rect | Drawing::Ellipse | Drawing::Arrow { .. },
                ..
            } => PendingAction::Drawing,
            EditAction::CreateBrowser { .. } => PendingAction::Browser,
            EditAction::CreateChanges { .. } => PendingAction::Changes,
            EditAction::CreateCode { require_location, .. } => PendingAction::Code { go_to: require_location },
            EditAction::Batch {
                edit: BatchEdit::Paste { ref notice, ref group, .. },
                ..
            } => PendingAction::Paste { notice: notice.clone(), group: group.clone() },
            EditAction::Batch { edit: BatchEdit::Arrange { .. }, .. } => PendingAction::Arrange,
            _ => PendingAction::Text,
        };
        self.request(epoch, self.next, action, pending)
    }

    /// Starts to follow the files of `terminal`, or stops, which takes the tile with it if there is one.
    pub(super) fn follow_files(&mut self, epoch: u64, terminal: String, enabled: bool, action: EditAction) -> Edit {
        self.next += 1;
        self.request(epoch, self.next, action, PendingAction::FollowFiles { enabled, terminal })
    }

    pub(super) fn follow_cleanup(&mut self, scene: &Scene) -> Option<Edit> {
        let Pending { step, action: PendingAction::FollowFiles { enabled: false, terminal }, .. } = self.pending.as_ref()? else {
            return None;
        };
        if scene.terminal(terminal)?.terminal_follows {
            return None;
        }
        // A report may have created its tile just before the host set follow=false.
        let action = super::code_tiles::follow_deletion(scene, terminal)?;
        let step = *step;
        self.landed(step);
        Some(self.request(scene.epoch, step, action, PendingAction::FollowCleanup))
    }

    pub fn group(&mut self, epoch: u64, edit: GroupEdit) -> Edit {
        self.next += 1;
        self.request(epoch, self.next, edit.action, edit.pending)
    }

    fn restack(
        &mut self,
        scene: &Scene,
        selection: &Selection,
        front: bool,
    ) -> Result<Option<Edit>, &'static str> {
        let Some(opening) = scene.opening.as_ref().filter(|_| !scene.closed) else {
            return Err("Board editing is unavailable.");
        };
        let Some(action) = selection.restack(scene, front)? else {
            return Ok(None);
        };
        self.next += 1;
        let pending = PendingAction::Restack {
            board: scene.board.clone(),
            opening: opening.clone(),
            front,
        };
        Ok(Some(self.request(scene.epoch, self.next, action, pending)))
    }

    pub fn begin_ink(&mut self) {
        if !self.queued.iter().any(|(edit, _)| matches!(edit, QueuedEdit::Ink(_)))
            && !matches!(self.pending, Some(Pending { action: PendingAction::Ink(_), .. }))
        {
            self.stroke_notice = None;
        }
    }

    pub fn queue_ink(&mut self, stroke: SavedStroke) {
        self.queued.push_back((QueuedEdit::Ink(stroke), self.stroke_failure));
    }

    pub fn ink_previews(&self) -> impl Iterator<Item = &SavedStroke> {
        self.pending.iter().filter_map(|pending| match &pending.action {
                PendingAction::Ink(stroke) => Some(stroke),
                _ => None,
            })
            .chain(self.queued.iter().filter_map(|(edit, _)| match edit {
                QueuedEdit::Ink(stroke) => Some(stroke),
                _ => None,
            }))
    }

    pub fn queue_style(&mut self, selection: &Selection, change: DrawingChange) {
        if selection.len() != 0 {
            self.queued.push_back((QueuedEdit::Style(selection.clone(), change), self.stroke_failure));
        }
    }

    pub fn queue_zoom(&mut self, selection: &Selection, zoom: ContentZoom) {
        if selection.len() != 0 {
            self.queued.push_back((QueuedEdit::Zoom(selection.clone(), zoom), self.stroke_failure));
        }
    }

    pub fn queue_draws(&mut self, was: &BoardObject, change: ReviewChange) {
        self.queue(QueuedEdit::Draws { was: Box::new(was.clone()), change });
    }

    /// Has the board keep what the user set of a changes tile or a call graph, in place of what it does not have yet.
    pub fn queue_review(&mut self, tile: &str, change: ReviewChange) {
        self.queued.retain(|(edit, _)| !matches!(edit, QueuedEdit::Review { tile: other, change: old }
            if other == tile && std::mem::discriminant(old) == std::mem::discriminant(&change)));
        self.queued.push_back((QueuedEdit::Review { tile: tile.to_owned(), change }, self.stroke_failure));
    }

    /// What the user set of the tile that the board does not have yet, the newest first.
    fn reviewed(&self, tile: &str) -> impl Iterator<Item = &ReviewChange> {
        let queued = self.queued.iter().rev().filter_map(|(edit, _)| match edit {
            QueuedEdit::Review { tile, change } => Some((tile, change)),
            _ => None,
        });
        let pending = self.pending.as_ref().and_then(|pending| match &pending.action {
            PendingAction::Review { tile, change } => Some((tile, change)),
            _ => None,
        });
        queued.chain(pending).filter(move |(other, _)| *other == tile).map(|(_, change)| change)
    }

    /// The viewed files of a changes tile that the board does not have yet.
    pub fn viewed(&self, tile: &str) -> Option<&Viewed> {
        self.reviewed(tile).find_map(|change| if let ReviewChange::Viewed(viewed) = change { Some(viewed) } else { None })
    }

    /// The expanded nodes of a call graph that the board does not have yet.
    pub fn expanded(&self, tile: &str) -> Option<&Vec<String>> {
        self.reviewed(tile).find_map(|change| if let ReviewChange::Expanded(nodes) = change { Some(nodes) } else { None })
    }

    /// Whether the board does not have every zoom yet that was asked for.
    pub fn zooming(&self) -> bool {
        self.queued.iter().any(|(edit, _)| matches!(edit, QueuedEdit::Zoom(..)))
            || matches!(&self.pending, Some(Pending { action: PendingAction::Style(targets), .. })
                if matches!(targets[0].after, DrawingChange::Zoom(_) | DrawingChange::TextSize(..)))
    }

    pub fn queue_replay(&mut self, direction: Replay) {
        if self.queued.iter().filter(|(edit, _)| matches!(edit, QueuedEdit::Replay(_))).count() >= REPLAY_LIMIT {
            self.notice = Some("Undo and redo queue is full.".into());
        } else {
            self.queued.push_back((QueuedEdit::Replay(direction), self.stroke_failure));
        }
    }

    pub fn next_queued_edit(&mut self, scene: &Scene) -> Option<Edit> {
        // Before an undo, which so takes back all that was typed.
        if !self.busy() && let Some(edit) = self.next_text(scene) {
            return Some(edit);
        }
        while !self.busy() {
            // The board's edits do not wait for git, but an undo does for the changes before it.
            let at = self.queued.iter().position(|(edit, _)| !matches!(edit, QueuedEdit::Change(_)))?;
            if (self.reviewing || at > 0) && matches!(self.queued[at].0, QueuedEdit::Replay(_)) {
                return None;
            }
            let (queued, stroke_failure) = self.queued.remove(at)?;
            let again = queued.again();
            let next = match queued {
                QueuedEdit::Move(mut gesture) => match gesture.rebase(scene, None) {
                    Ok(()) => self.frame(scene.epoch, gesture),
                    Err(notice) => {
                        drop_its_undo(&mut self.queued);
                        self.refuse(notice)
                    }
                },
                QueuedEdit::Aim(aim, to) => {
                    scene.object(&aim.id).map(|arrow| self.aim(scene.epoch, Aim { rev: arrow.rev, ..aim }, to))
                }
                QueuedEdit::Author(mut action) => {
                    if let EditAction::Batch { rev, .. } = &mut action {
                        *rev = scene.revision;
                    }
                    Some(self.author(scene.epoch, action))
                }
                QueuedEdit::Arrange(command, selection) => match command.action(&selection, scene) {
                    Ok(action) => action.map(|action| self.author(scene.epoch, action)),
                    Err(notice) => self.refuse(notice),
                },
                QueuedEdit::Group(command, selection) => match command.action(&selection, scene) {
                    Ok(edit) => Some(self.group(scene.epoch, edit)),
                    Err(notice) => self.refuse(notice),
                },
                QueuedEdit::Restack(selection, front) => match self.restack(scene, &selection, front) {
                    Ok(edit) => edit,
                    Err(notice) => self.refuse(notice),
                },
                QueuedEdit::Close(ids, after) => self.close(scene, ids, after),
                QueuedEdit::Replay(direction) => self.replay(scene.epoch, direction, Some(scene)),
                QueuedEdit::Ink(stroke) => {
                    self.next += 1;
                    Some(self.request(scene.epoch, self.next, stroke.action(), PendingAction::Ink(stroke)))
                }
                QueuedEdit::Style(selection, change) => {
                    let targets = selection.objects(scene).filter_map(|object| {
                        let before = current_style(object, change)?;
                        (before != change).then(|| StyleTarget { id: object.id.clone(), before, after: change })
                    }).collect();
                    self.restyle(scene, targets)
                }
                QueuedEdit::Zoom(selection, zoom) => {
                    let targets = selection.objects(scene).filter_map(|object| {
                        let (before, after) = zoom.change(object)?;
                        Some(StyleTarget { id: object.id.clone(), before, after })
                    }).collect();
                    self.restyle(scene, targets)
                }
                QueuedEdit::Review { tile, change } => scene.object(&tile).map(|object| {
                    self.next += 1;
                    let action = EditAction::Review { id: tile.clone(), rev: object.rev, change: change.clone() };
                    self.request(scene.epoch, self.next, action, PendingAction::Review { tile, change })
                }),
                QueuedEdit::Draws { was, change } => match scene.object(&was.id).filter(|object| {
                    object.same_page(&was) && object.page.as_ref().map(|page| &page.url) == was.page.as_ref().map(|page| &page.url)
                }) {
                    Some(object) => {
                        self.next += 1;
                        let action = EditAction::Review { id: was.id.clone(), rev: object.rev, change: change.clone() };
                        Some(self.request(scene.epoch, self.next, action, PendingAction::Review { tile: was.id, change }))
                    }
                    None => self.refuse("Not moved: the page changed meanwhile."),
                },
                QueuedEdit::Follow(id, enabled) => scene.terminal(&id).filter(|terminal| terminal.terminal_follows != enabled).map(|terminal| {
                    // easld closes the terminal's follow mode in the same undo step when its tile is deleted.
                    let action = if enabled { None } else { super::code_tiles::follow_deletion(scene, &id) }
                        .unwrap_or_else(|| EditAction::FollowFiles { id: id.clone(), rev: terminal.rev, enabled });
                    self.follow_files(scene.epoch, id, enabled, action)
                }),
                QueuedEdit::Change(_) => unreachable!("passed over above"),
            };
            if let Some(pending) = &mut self.pending {
                pending.stroke_failure = stroke_failure;
                pending.on = scene.revision;
                pending.again = again.filter(|_| next.as_ref().is_some_and(|edit| !matches!(edit.action, EditAction::Delete { .. })));
                return next;
            }
        }
        None
    }

    fn restyle(&mut self, scene: &Scene, targets: Vec<StyleTarget>) -> Option<Edit> {
        let action = Self::style_action(scene, &targets, Replay::Redo).0?;
        self.next += 1;
        Some(self.request(scene.epoch, self.next, action, PendingAction::Style(targets)))
    }

    fn style_action(
        scene: &Scene, targets: &[StyleTarget], direction: Replay,
    ) -> (Option<EditAction>, Vec<usize>) {
        let mut skipped = Vec::new();
        let changes: Vec<_> = targets.iter().enumerate().filter_map(|(index, target)| {
            let (old, new) = match direction {
                Replay::Undo => (target.after, target.before),
                Replay::Redo => (target.before, target.after),
            };
            if let Some(object) = scene.object(&target.id).filter(|object| {
                !object.archived() && current_style(object, old) == Some(old)
            }) {
                Some((target.id.clone(), object.rev, new))
            } else {
                skipped.push(index);
                None
            }
        }).collect();
        let action = (!changes.is_empty()).then_some(EditAction::Batch {
            rev: scene.revision,
            edit: BatchEdit::Restyle { changes },
        });
        (action, skipped)
    }

    fn replay(&mut self, epoch: u64, direction: Replay, scene: Option<&Scene>) -> Option<Edit> {
        if self.busy() {
            self.queue_replay(direction);
            return None;
        }
        if self.shared && !std::mem::take(&mut self.own_next) {
            return Some(self.replay_latest(epoch, direction, scene));
        }
        let passed = std::mem::take(&mut self.passed);
        let here = |step: &&u64| self.here(**step, &passed, scene);
        let (step, action, empty) = match direction {
            Replay::Undo => (self.undo.iter().rev().find(here), EditAction::Undo, "Nothing to undo."),
            Replay::Redo => (self.redo.iter().rev().find(here), EditAction::Redo, "Nothing to redo."),
        };
        let Some(&step) = step else {
            // With nothing older to go on to, the notice says why it was refused.
            if passed.is_empty() {
                self.notice = Some(empty.into());
            }
            return None;
        };
        if let Some(editor) = self.texts.let_go.remove(&step) {
            self.undo.retain(|&local| local != step);
            self.texts.left.push(editor);
            return None;
        }
        if let Some(review) = self.reviews.get(&step) {
            self.review_replay = Some(ReviewReplay { step, passed, direction, review: review.step.clone() });
            self.begin_review();
            return None;
        }
        if let Some(targets) = self.styles.get(&step) {
            let (action, skipped) = Self::style_action(scene?, targets, direction);
            if let Some(action) = action {
                return Some(self.request(epoch, step, action, PendingAction::StyleReplay { direction, skipped }));
            }
            self.styles.remove(&step);
            match direction {
                Replay::Undo => self.undo.retain(|&local| local != step),
                Replay::Redo => self.redo.retain(|&local| local != step),
            }
            self.notice = Some("Drawing style changed on the host.".into());
            return None;
        }
        Some(self.request(epoch, step, action, PendingAction::Replay(direction)))
    }

    /// Whether `step` can be replayed on the board of `scene`: another board's reviews wait for that
    /// board, and `passed` are refused.
    fn here(&self, step: u64, passed: &[u64], scene: Option<&Scene>) -> bool {
        !passed.contains(&step) && self.reviews.get(&step)
            .is_none_or(|review| scene.is_some_and(|scene| scene.board == review.step.board))
    }

    /// Asks the host for the board's latest change after this window's own latest step, and to redo,
    /// for one from before the step that it would redo.
    fn replay_latest(&mut self, epoch: u64, direction: Replay, scene: Option<&Scene>) -> Edit {
        let ends = self.ends.take();
        let agreed = ends.is_some();
        let made_at = |step: Option<&u64>| self.made_at.get(step?).copied();
        let here = |step: &&u64| self.here(**step, &self.passed, scene);
        let redo = direction == Replay::Redo;
        let change = match ends {
            Some((at, ends)) => LatestChange { redo, after: at - 1, until: Some(at), ends },
            None => LatestChange {
                redo,
                after: made_at(self.undo.iter().rev().find(here)).unwrap_or(0),
                until: made_at(self.redo.iter().rev().find(here)).filter(|_| redo),
                ends: Vec::new(),
            },
        };
        self.next += 1;
        self.request(epoch, self.next, EditAction::Latest(change), PendingAction::Latest { direction, agreed })
    }

    /// Replays the change made `at` that revision, which ends `terminals`, as the user agreed to, if it is still
    /// the next one.
    pub fn replay_ending(&mut self, direction: Replay, at: u64, terminals: Vec<String>) {
        self.ends = Some((at, terminals));
        self.queued.push_front((QueuedEdit::Replay(direction), self.stroke_failure));
    }

    fn push_undo(&mut self, step: u64) {
        if self.undo.len() == HISTORY_LIMIT
            && let Some(step) = self.undo.pop_front()
        {
            self.styles.remove(&step);
            self.reviews.remove(&step);
            self.texts.let_go.remove(&step);
            self.made_at.remove(&step);
        }
        self.made_at.entry(step).or_insert(self.revision);
        self.undo.push_back(step);
    }

    fn landed(&mut self, step: u64) {
        // Git can end while the host still answers a redo, which needs its step.
        let waits = self.pending.as_ref().map(|pending| pending.step);
        self.redo.retain(|local| {
            let keep = Some(*local) == waits;
            if !keep {
                self.styles.remove(local);
                self.reviews.remove(local);
                self.made_at.remove(local);
            }
            keep
        });
        // The host's history has the others.
        if !self.shared || self.reviews.contains_key(&step) || self.texts.let_go.contains_key(&step) {
            self.push_undo(step);
        }
    }

    /// The next write of what one step takes several for, if the last one landed.
    pub fn goes_on(&mut self, result: &Result<EditOutcome, TransportError>, scene: &Scene) -> Option<Edit> {
        match result {
            Ok(EditOutcome::Updated) => self.follow_cleanup(scene),
            Ok(EditOutcome::Deleted) => self.close_next(scene),
            _ => None,
        }
    }

    pub fn finish(&mut self, result: Result<EditOutcome, TransportError>) -> Finished {
        let Some(mut pending) = self.pending.take() else {
            return Finished::Edit;
        };
        self.making.clear();
        let tries = std::mem::take(&mut self.refused);
        // The newer board is here before the answer. Without one, the host refuses it for another reason.
        let stale = tries < TRIES && self.revision > pending.on
            && matches!(&result, Err(TransportError::Server { code, .. }) if code == "conflict");
        if stale || matches!(result, Err(TransportError::Unsent | TransportError::Unconfirmed)) {
            let again = match pending.action {
                PendingAction::Frame(mut gesture) => {
                    gesture.unsure = matches!(result, Err(TransportError::Unconfirmed));
                    Ok(QueuedEdit::Move(gesture))
                }
                action if stale => pending.again.take().ok_or(action),
                action => Err(action),
            };
            match again {
                Ok(edit) => {
                    self.refused = if stale { tries + 1 } else { 0 };
                    self.queued.push_front((edit, pending.stroke_failure));
                    return Finished::Edit;
                }
                Err(action) => pending.action = action,
            }
        }
        if result.is_err() {
            self.queued.retain(|(edit, _)| !matches!(edit, QueuedEdit::Replay(_)));
            self.passed.clear();
        } else if pending.stroke_failure == self.stroke_failure
            && !matches!(pending.action, PendingAction::Ink(_))
        {
            self.stroke_notice = None;
        }
        if result.is_err() && matches!(pending.action, PendingAction::Close { begun: true, .. }) {
            // What went before the refusal can come back.
            self.landed(pending.step);
        }
        if matches!(pending.action, PendingAction::Text) {
            if result.is_ok() && self.shared {
                self.landed(pending.step);
            } else if result.is_ok() {
                self.undo.retain(|&step| step != pending.step);
                self.landed(pending.step);
                // It can land after a move that came later, as on the host.
                let later = self.undo.iter().rev().take_while(|&&step| step >= pending.step).count();
                let at = self.undo.len() - later;
                self.undo.pop_back();
                self.undo.insert(at, pending.step);
            }
            return match self.texts.wrote(pending.step, result) {
                Wrote::Made(id) => Finished::Typed(id),
                Wrote::Unmade => {
                    self.undo.retain(|&step| step != pending.step);
                    Finished::Edit
                }
                Wrote::Text => Finished::Edit,
            };
        }
        if matches!(pending.action, PendingAction::Drawing) && self.texts.awaits(pending.step) {
            if result.is_ok() {
                self.landed(pending.step);
            }
            return match self.texts.wrote(pending.step, result) {
                Wrote::Made(id) => Finished::Drawn(id),
                Wrote::Text | Wrote::Unmade => Finished::Edit,
            };
        }
        if matches!(pending.action, PendingAction::Code { go_to: true }) {
            return match result {
                Ok(EditOutcome::Created(id)) => {
                    self.landed(pending.step);
                    Finished::GoToCode(CodeCreation::Created(id))
                }
                Err(TransportError::Server { code, .. }) if code == "conflict" => {
                    Finished::GoToCode(CodeCreation::Conflict)
                }
                Err(_) => Finished::GoToCode(CodeCreation::Refused),
                Ok(_) => unreachable!("edit response type follows its request"),
            };
        }
        let text = match (pending.action, result) {
            (PendingAction::Frame(gesture), Ok(EditOutcome::Updated)) => {
                self.landed(pending.step);
                if gesture.handle.is_some() {
                    "Resized."
                } else {
                    "Moved."
                }
            }
            (PendingAction::Terminal, Ok(EditOutcome::Created(id))) => {
                self.landed(pending.step);
                self.notice = Some("Terminal created.".into());
                return Finished::Terminal(id);
            }
            (PendingAction::Editor, Ok(EditOutcome::Created(id))) => {
                self.landed(pending.step);
                return Finished::Editor(id);
            }
            (PendingAction::Browser, Ok(EditOutcome::Created(id))) => {
                self.landed(pending.step);
                self.notice = Some("Browser created.".into());
                return Finished::Browser(id);
            }
            (PendingAction::Changes, Ok(EditOutcome::Created(id))) => {
                self.landed(pending.step);
                return Finished::Changes(id);
            }
            (PendingAction::Code { go_to: false }, Ok(EditOutcome::Created(id))) => {
                self.landed(pending.step);
                self.notice = Some("Code opened.".into());
                return Finished::Code(id);
            }
            (PendingAction::Drawing, Ok(EditOutcome::Created(id))) => {
                self.landed(pending.step);
                self.texts.made(pending.step, &id);
                self.notice = Some("Drawing created.".into());
                return Finished::Drawn(id);
            }
            (PendingAction::Ink(_), Ok(EditOutcome::Created(_))) => {
                self.landed(pending.step);
                "Drawing created."
            }
            (PendingAction::Ink(_), Err(error)) => {
                self.warn_stroke(if matches!(error, TransportError::Unconfirmed) {
                    "Stroke save unconfirmed."
                } else {
                    "Stroke not saved."
                });
                return Finished::Edit;
            }
            (PendingAction::Style(targets), Ok(EditOutcome::Updated)) => {
                self.landed(pending.step);
                let mut levels = targets.iter().filter_map(|target| match target.after {
                    DrawingChange::Zoom(level) | DrawingChange::TextSize(level, _) => Some(level),
                    _ => None,
                });
                let zoomed = levels.next().map(|level| {
                    if levels.all(|other| other == level) {
                        format!("Content zoom {}%", (level + 5) / 10).into()
                    } else {
                        "Content zoomed.".into()
                    }
                });
                if !self.shared {
                    self.styles.insert(pending.step, targets);
                }
                if zoomed.is_some() {
                    self.notice = zoomed;
                    return Finished::Edit;
                }
                "Drawing style updated."
            }
            (PendingAction::StyleReplay { direction, skipped }, Ok(EditOutcome::Updated)) => {
                let skipped_count = skipped.len();
                // Its step can have gone while the host answered, if the history was full.
                if let Some(targets) = self.styles.get_mut(&pending.step) {
                    let mut skipped = skipped.into_iter().peekable();
                    let mut index = 0;
                    targets.retain(|_| {
                        let keep = skipped.next_if_eq(&index).is_none();
                        index += 1;
                        keep
                    });
                }
                let done = match direction {
                    Replay::Undo => {
                        self.undo.retain(|&local| local != pending.step);
                        self.redo.push(pending.step);
                        "Undone."
                    }
                    Replay::Redo => {
                        self.redo.retain(|&local| local != pending.step);
                        self.push_undo(pending.step);
                        "Redone."
                    }
                };
                if skipped_count != 0 {
                    self.notice = Some(format!("{done} Skipped {skipped_count} changed on the host.").into());
                    return Finished::Edit;
                }
                done
            }
            (PendingAction::Close { after, .. }, Ok(EditOutcome::Deleted)) => {
                self.landed(pending.step);
                self.notice = Some("Deleted.".into());
                return Finished::Closed(after);
            }
            (PendingAction::FollowFiles { enabled, .. }, Ok(EditOutcome::Updated | EditOutcome::Deleted)) => {
                self.landed(pending.step);
                if enabled { "Following files." } else { "Stopped following files." }
            }
            (PendingAction::FollowCleanup, Ok(EditOutcome::Deleted)) => "Stopped following files.",
            (PendingAction::Review { .. }, Ok(EditOutcome::Updated)) => {
                self.landed(pending.step);
                return Finished::Edit;
            }
            (PendingAction::Arrange, Ok(EditOutcome::Updated)) => {
                self.landed(pending.step);
                "Arranged."
            }
            (PendingAction::Aim, Ok(EditOutcome::Updated)) => {
                self.landed(pending.step);
                return Finished::Edit;
            }
            (PendingAction::Ungroup(members), Ok(EditOutcome::Deleted)) => {
                self.landed(pending.step);
                self.notice = Some("Ungrouped.".into());
                return Finished::Ungrouped(members);
            }
            (PendingAction::Group, Ok(EditOutcome::Created(id))) => {
                self.landed(pending.step);
                self.texts.made(pending.step, &id);
                self.notice = Some("Grouped.".into());
                return Finished::Grouped(id);
            }
            (PendingAction::Paste { notice, group }, Ok(EditOutcome::Pasted { ids, bounds, first })) => {
                self.landed(pending.step);
                self.notice = Some(notice.into());
                return Finished::Pasted { ids, group, bounds, first };
            }
            (PendingAction::Paste { .. }, Err(TransportError::Server { message, .. })) => {
                self.notice = Some(super::short_line(&message).into());
                return Finished::Edit;
            }
            (
                PendingAction::Restack { board, opening, front },
                Ok(EditOutcome::Restacked { disconnected }),
            ) => {
                self.landed(pending.step);
                if disconnected {
                    self.resume_restack = Some((board, opening));
                }
                if front { "Brought to front." } else { "Sent to back." }
            }
            (
                PendingAction::Restack { board, opening, .. },
                Err(error @ TransportError::PartialRestack { disconnected, .. }),
            ) => {
                self.landed(pending.step);
                if disconnected {
                    self.resume_restack = Some((board, opening));
                }
                self.notice = Some(error.to_string().into());
                return Finished::Edit;
            }
            (
                PendingAction::Replay(direction),
                Ok(EditOutcome::Replayed {
                    step,
                    pushed,
                    retired,
                    kept,
                }),
            ) => {
                // The host's history knows nothing of the reviews between its own steps.
                let reviews = &self.reviews;
                match (direction, step, retired) {
                    (Replay::Undo, Some(step), false) => {
                        self.undo.retain(|local| *local < step || reviews.contains_key(local));
                    }
                    (Replay::Undo, Some(step), true) => self.undo.retain(|&local| local != step),
                    (Replay::Undo, None, _) => self.undo.retain(|local| reviews.contains_key(local)),
                    (Replay::Redo, Some(_), _) => self.redo.retain(|&local| local != pending.step),
                    (Replay::Redo, None, _) => self.redo.retain(|local| reviews.contains_key(local)),
                }
                if let Some(step) = step.filter(|_| pushed && !retired) {
                    match direction {
                        Replay::Undo => self.redo.push(step),
                        Replay::Redo => self.push_undo(step),
                    }
                }
                self.styles.retain(|step, _| self.undo.contains(step) || self.redo.contains(step));
                if retired {
                    "That edit is no longer in host history."
                } else if kept && !pushed {
                    NEWER_KEPT
                } else if kept {
                    "Replayed the edit and kept newer host changes."
                } else if step.is_some() {
                    match direction {
                        Replay::Undo => "Undone.",
                        Replay::Redo => "Redone.",
                    }
                } else {
                    match direction {
                        Replay::Undo => "Nothing to undo.",
                        Replay::Redo => "Nothing to redo.",
                    }
                }
            }
            (PendingAction::Latest { agreed: true, .. }, Ok(EditOutcome::Latest(None))) => NEWER_KEPT,
            (PendingAction::Latest { direction, .. }, Ok(EditOutcome::Latest(None))) => {
                self.own_next = true;
                self.queued.push_front((QueuedEdit::Replay(direction), self.stroke_failure));
                return Finished::Edit;
            }
            (PendingAction::Latest { direction, .. }, Ok(EditOutcome::Latest(Some(LatestReplay { at, did, by, kept, ends })))) => {
                if !ends.is_empty() {
                    self.queued.retain(|(edit, _)| !matches!(edit, QueuedEdit::Replay(_)));
                    return Finished::Ends { direction, at, terminals: ends };
                }
                self.passed.clear();
                let done = match direction {
                    Replay::Undo => "Undid",
                    Replay::Redo => "Redid",
                };
                let by = by.map(|by| super::short_line(&by) + " ").unwrap_or_default();
                let kept = if kept == 0 { String::new() } else { format!(" · {kept} not restored") };
                self.notice = Some(format!("{done}: {by}{did}{kept}").into());
                return Finished::Edit;
            }
            (_, Err(TransportError::Unsent)) => "Edit not sent. The board is no longer current.",
            (_, Err(TransportError::Unscoped)) => {
                "Board editing requires a host that reports its opening."
            }
            (_, Err(TransportError::Unconfirmed)) => {
                self.notice = Some(format!("Disconnected. {UNKNOWN_EDIT}").into());
                return Finished::Edit;
            }
            (_, Err(error)) => {
                self.notice = Some(format!("Host refused edit: {error}").into());
                return Finished::Edit;
            }
            _ => unreachable!("edit response type follows its request"),
        };
        self.notice = Some(text.into());
        Finished::Edit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn follow_files_removes_its_tile_in_one_undo_step() {
        let scene = |rev: u64, follow: bool, tile: bool| {
            let mut objects = vec![
                json!({"id":"obj_term","type":"terminal","z":1,"rev":rev,"frame":{"x":0,"y":0,"w":220,"h":140},"props":{"follow":follow}}),
            ];
            objects.extend(tile.then(|| json!({"id":"obj_follow","type":"code","z":2,"rev":1,
                "frame":{"x":240,"y":0,"w":220,"h":140},"props":{"followOf":"obj_term","path":"src/main.rs"}})));
            let snapshot = json!({"board":"brd_edit","root":"/edit","revision":rev,"objects":objects});
            Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
        };
        let delete = EditAction::Delete { id: "obj_follow".into() };
        let disable = EditAction::FollowFiles { id: "obj_term".into(), rev: 1, enabled: false };

        // The host switches the terminal off with its tile.
        let mut edits = Edits::default();
        let tile = super::super::code_tiles::follow_deletion(&scene(1, true, true), "obj_term").unwrap();
        assert_eq!(tile, delete);
        let stop = edits.follow_files(1, "obj_term".into(), false, tile);
        edits.finish(Ok(EditOutcome::Deleted));
        assert_eq!(edits.notice.as_deref(), Some("Stopped following files."));
        assert_eq!(edits.undo.into_iter().collect::<Vec<_>>(), [stop.step]);

        // A report makes the tile while the host switches the terminal off.
        let mut edits = Edits::default();
        let stop = edits.follow_files(1, "obj_term".into(), false, disable);
        let removal = edits.follow_cleanup(&scene(2, false, true)).unwrap();
        assert_eq!((removal.step, &removal.viewer), (stop.step, &stop.viewer));
        assert_eq!(removal.action, delete);
        edits.finish(Ok(EditOutcome::Deleted));
        assert_eq!(edits.undo.into_iter().collect::<Vec<_>>(), [stop.step]);
    }

    #[test]
    fn long_freehand_strokes_keep_endpoints_in_board_coordinates() {
        let mut camera = Camera::default();
        camera.zoom_to(0.5, [0., 0.]);
        camera.pan([30., -10.]);
        let mut path = Freehand::new([70., 45.]);
        for step in 1..=2000 {
            path.motion([70. + f64::from(step), 45. + f64::from(step % 30)]);
        }
        let at = [2071., 65.];
        path.motion(at);
        let stroke = path.stroke(camera, DrawingStyle::default());
        let points = &stroke.points;
        let frame = stroke.frame;
        let world = |p: [f64; 2]| [frame.x + p[0], frame.y + p[1]];
        assert_eq!(world(points[0]), camera.world([70., 45.]));
        assert_eq!(world(*points.last().unwrap()), camera.world(at));
        assert!(points.len() <= INK_POINTS);
        assert!(points.iter().all(|&[x, y]| x > 0. && y > 0. && x < frame.w && y < frame.h));
    }

    #[test]
    fn every_representable_tooth_survives_a_long_freehand_stroke() {
        let at = |i: usize| {
            let rise = (i % 32).min(32 - i % 32);
            [i as f64, rise as f64]
        };
        let mut path = Freehand::new(at(0));
        for i in 1..=6400 {
            path.motion(at(i));
        }
        let camera = Camera::default();
        let stroke = path.stroke(camera, DrawingStyle::default());
        let saved: Vec<_> = stroke.screen_points(camera).collect();
        assert!(saved.len() <= INK_POINTS);
        for i in (0..=6400).step_by(16) {
            assert!(saved.contains(&at(i)), "missing tooth at {i}");
        }
    }

    #[test]
    fn over_budget_freehand_keeps_teeth_on_both_sides_across_every_lane() {
        for (rows, turns, oversampled) in [(8, 180, false), (12, 217, true)] {
            let at = |row: usize, tooth: usize| {
                let x = if row.is_multiple_of(2) { tooth } else { turns - 1 - tooth };
                [(6 * x) as f64, (60 * row + 16 * (x % 2)) as f64]
            };
            let mut path = Freehand::new(at(0, 0));
            for row in 0..rows {
                for tooth in 0..turns {
                    let [x, y] = at(row, tooth);
                    if oversampled && tooth > 0 {
                        let [px, py] = at(row, tooth - 1);
                        path.motion([(px + x) / 2., (py + y) / 2.]);
                    }
                    path.motion([x, y]);
                }
            }
            let key = |point: [f64; 2]| point.map(f64::to_bits);
            let keeps_teeth = |kept: HashSet<_>| {
                for row in 0..rows {
                    for start in 0..=turns - 32 {
                        for side in 0..2 {
                            assert!(
                                (start + side..start + 32).step_by(2)
                                    .any(|tooth| kept.contains(&key(at(row, tooth)))),
                                "{rows} lanes: no teeth on side {side} of lane {row} near {start}"
                            );
                        }
                    }
                }
            };
            keeps_teeth(path.points().map(key).collect());
            let camera = Camera::default();
            let stroke = path.stroke(camera, DrawingStyle::default());
            assert!(stroke.points.len() <= INK_POINTS);
            keeps_teeth(stroke.screen_points(camera).map(key).collect());
        }
    }

    #[test]
    fn exact_backtracking_saves_no_zero_length_segments() {
        let start = [0., 200.];
        let turn = [400., 200.];
        let mut path = Freehand::new(start);
        for i in 1..9000 {
            path.motion(if i % 2 == 0 { start } else { turn });
        }
        let camera = Camera::default();
        let stroke = path.stroke(camera, DrawingStyle::default());
        let saved: Vec<_> = stroke.screen_points(camera).collect();
        assert_eq!(saved.first(), Some(&start));
        assert_eq!(saved.last(), Some(&turn));
        assert!((2..=INK_POINTS).contains(&saved.len()));
        assert!(saved.windows(2).all(|segment| segment[0] != segment[1]));
    }

    #[test]
    fn lasso_selects_frame_intersections_and_stroke_paths_but_not_a_corner_of_its_bounds() {
        let triangle = Polygon::new([[0., 0.], [100., 0.], [0., 100.]].into_iter()).unwrap();
        assert!(triangle.touches(Frame { x: 38., y: 40., w: 20., h: 20. }));
        assert!(!triangle.touches(Frame { x: 60., y: 60., w: 10., h: 10. }));
        assert!(triangle.touches(Frame { x: -5., y: -5., w: 110., h: 110. }));
        let frame = Frame { x: 40., y: 40., w: 45., h: 45. };
        assert!(triangle.touches_stroke(&[[0., 40.], [5., 5.], [40., 0.]], frame, 1.));
        assert!(!triangle.touches_stroke(&[[0., 40.], [40., 0.]], frame, 1.));
        assert!(triangle.touches_stroke(&[[20., 0.]], frame, 1.));
        assert!(Polygon::new([[10., 10.], [10., 11.]].into_iter()).is_none());
        for vertical in [false, true] {
            let point = |x, y| if vertical { [y, x] } else { [x, y] };
            let sweep = Polygon::new([point(0., 20.), point(100., 20.)].into_iter()).unwrap();
            assert!(sweep.touches(Frame { x: 15., y: 15., w: 10., h: 10. }));
            assert!(!sweep.touches(Frame { x: 35., y: 35., w: 10., h: 10. }));
            assert!(sweep.touches_stroke(&[[0., 10.], [10., 0.]], Frame { x: 15., y: 15., w: 10., h: 10. }, 1.));
        }
    }

    #[test]
    fn simplifying_a_long_lasso_path_does_not_turn_it_into_a_click() {
        let start = [10., 10.];
        let viewport = Frame { x: 0., y: 0., w: 100., h: 100. };
        let mut lasso = Lasso::new(start, false);
        lasso.motion([17., 10.], viewport);
        for _ in 0..=2 * INK_POINTS {
            lasso.motion([15., 10.], viewport);
            lasso.motion(start, viewport);
        }
        assert!(!lasso.clicked());
    }

    fn scene(rev: u64, on_board: bool) -> Scene {
        let objects = if on_board {
            vec![json!({
                "id": "obj_note", "type": "note", "z": 1, "rev": rev,
                "frame": {"x": 100, "y": 50, "w": 80, "h": 60}, "props": {}
            })]
        } else {
            Vec::new()
        };
        let snapshot = json!({
            "board": "brd_edit", "root": "/edit", "revision": rev, "objects": objects,
        });
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    #[test]
    fn arrange_aligns_all_edges_and_distributes_unequal_sizes_by_gap() {
        let frames = [
            Frame { x: 0., y: 50., w: 100., h: 80. },
            Frame { x: 110., y: 140., w: 80., h: 100. },
            Frame { x: 400., y: 310., w: 150., h: 120. },
        ];
        let ids = ["obj_first", "obj_middle", "obj_last"];
        let objects: Vec<_> = ids.into_iter().zip(frames).map(|(id, frame)| json!({
            "id": id, "type": "note", "z": 1, "rev": 1, "frame": frame, "props": {},
        })).collect();
        let snapshot = json!({
            "board": "brd_arrange", "root": "/arrange", "revision": 1, "objects": objects,
        });
        let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let mut selection = Selection::default();
        selection.replace(ids.into_iter());
        for (vertical, targets) in [(false, [0., 275., 550.]), (true, [50., 240., 430.])] {
            for (edge, target) in [Edge::Start, Edge::Middle, Edge::End].into_iter().zip(targets) {
                let Some(EditAction::Batch { edit: BatchEdit::Arrange { moves }, .. }) =
                    (Arrange::Align { vertical, edge }).action(&selection, &scene).unwrap()
                else { panic!("expected translations") };
                for (id, frame) in ids.into_iter().zip(frames) {
                    let delta = moves.iter().find(|(candidate, _)| candidate == id).map_or([0., 0.], |(_, delta)| *delta);
                    let (start, span) = if vertical {
                        assert_eq!(delta[0], 0.);
                        (frame.y + delta[1], frame.h)
                    } else {
                        assert_eq!(delta[1], 0.);
                        (frame.x + delta[0], frame.w)
                    };
                    let edge = match edge { Edge::Start => start, Edge::Middle => start + span / 2., Edge::End => start + span };
                    assert_eq!(edge, target);
                }
            }
        }
        for (vertical, delta) in [(false, [100., 0.]), (true, [0., 30.])] {
            let command = Arrange::Distribute { vertical };
            let Some(EditAction::Batch { edit: BatchEdit::Arrange { moves }, .. }) = command.action(&selection, &scene).unwrap()
            else { panic!("expected translations") };
            assert_eq!(moves, vec![("obj_middle".to_owned(), delta)]);
        }
        selection.toggle("obj_middle");
        assert!((Arrange::Distribute { vertical: false }).action(&selection, &scene).unwrap().is_none());
    }

    #[test]
    fn arrange_count_stops_at_three_independent_objects_without_counting_nested_members() {
        let frame = json!({"x": 10, "y": 10, "w": 80, "h": 50});
        let children: Vec<_> = (0..1200).map(|i| format!("obj_child_{i}")).collect();
        let mut objects = vec![
            json!({"id": "obj_outer", "type": "group", "z": 1, "rev": 1, "frame": frame, "props": {"members": ["obj_inner"]}}),
            json!({"id": "obj_inner", "type": "group", "z": 2, "rev": 1, "frame": frame, "props": {"members": children}}),
        ];
        objects.extend(children.iter().map(|id| json!({
            "id": id, "type": "note", "z": 3, "rev": 1, "frame": frame, "props": {},
        })));
        for id in ["obj_left", "obj_right"] {
            objects.push(json!({"id": id, "type": "note", "z": 4, "rev": 1, "frame": frame, "props": {}}));
        }
        let scene = Scene::from_snapshot(serde_json::from_str(&json!({
            "board": "brd_edit", "root": "/edit", "revision": 1, "objects": objects,
        }).to_string()).unwrap());
        let mut selection = Selection::default();
        selection.replace(children.iter().map(String::as_str));
        assert_eq!(arrange_count(&selection, &scene), 3);
        selection.toggle("obj_outer");
        assert_eq!(arrange_count(&selection, &scene), 1);
        selection.toggle("obj_inner");
        assert_eq!(arrange_count(&selection, &scene), 1);
        selection.toggle("obj_left");
        assert_eq!(arrange_count(&selection, &scene), 2);
        selection.toggle("obj_right");
        assert_eq!(arrange_count(&selection, &scene), 3);
    }

    #[test]
    fn shapes_normalize_a_reverse_drag_at_zoom_and_do_not_create_specks() {
        let board = scene(1, false);
        let mut zoom = Camera::default();
        zoom.zoom_to(0.5, [0., 0.]);
        let frame = Frame {
            x: 40.,
            y: 20.,
            w: 80.,
            h: 60.,
        };
        for (kind, drawing) in [
            (ShapeTool::Rect, Drawing::Rect),
            (ShapeTool::Ellipse, Drawing::Ellipse),
        ] {
            let mut drag = DrawGesture::shape(kind, [60., 40.]);
            let draft = |drag: &DrawGesture| drag.draft(zoom, &board, |_| None);
            assert!(draft(&drag).is_none());
            drag.pointer.motion([57.5, 39.]);
            assert!(draft(&drag).is_none());
            drag.pointer.motion([55., 40.]);
            assert!(draft(&drag).is_none());
            drag.pointer.motion([20., 10.]);
            assert_eq!(
                draft(&drag).and_then(|draft| draft.action(DrawingStyle::default())),
                Some(EditAction::CreateDrawing { frame, drawing, style: DrawingStyle::default() })
            );
            let mut active = Some(Drag::Draw(drag));
            assert_eq!(Drag::cancel_canvas(&mut active), Some([20., 10.]));
            assert!(active.is_none());
        }
    }

    #[test]
    fn text_click_uses_a_default_frame_and_drag_sizes_it() {
        let board = scene(1, false);
        let mut drag = DrawGesture::shape(ShapeTool::Text, [100., 80.]);
        let draft = |drag: &DrawGesture| {
            drag.draft(Camera::default(), &board, |_| None)
                .unwrap()
                .frame()
        };
        assert_eq!(
            draft(&drag),
            Frame {
                x: 100.,
                y: 80.,
                w: 240.,
                h: 64.
            }
        );
        drag.pointer.motion([40., 84.]);
        assert_eq!(
            draft(&drag),
            Frame {
                x: 40.,
                y: 80.,
                w: 60.,
                h: 32.
            }
        );
    }

    #[test]
    fn arrow_keeps_world_points_and_only_binds_objects_still_on_the_board() {
        let board = scene(1, true);
        let removed = scene(2, false);
        let camera = Camera::default();
        let mut drag = DrawGesture::arrow([140., 80.], board.object("obj_note"));
        drag.pointer.motion([250., 80.]);
        let to = ArrowEndpoint::Point { point: [250., 80.] };
        assert_eq!(
            drag.draft(camera, &board, |_| None).and_then(|draft| draft.action(DrawingStyle::default())),
            Some(EditAction::CreateDrawing {
                frame: Frame {
                    x: 186.,
                    y: 80.,
                    w: 64.,
                    h: 0.
                },
                drawing: Drawing::Arrow {
                    from: ArrowEndpoint::Object {
                        object: "obj_note".into()
                    },
                    to: to.clone()
                },
                style: DrawingStyle::default(),
            })
        );
        assert_eq!(
            drag.draft(camera, &removed, |_| None)
                .and_then(|draft| draft.action(DrawingStyle::default())),
            Some(EditAction::CreateDrawing {
                frame: Frame {
                    x: 140.,
                    y: 80.,
                    w: 110.,
                    h: 0.
                },
                drawing: Drawing::Arrow {
                    from: ArrowEndpoint::Point { point: [140., 80.] },
                    to
                },
                style: DrawingStyle::default(),
            })
        );
    }

    fn start(scene: &Scene, handle: Option<Handle>) -> Gesture {
        Gesture::new(scene, &scene.objects[0], [100., 50.], 0.5, handle)
    }

    fn many(revision: u64) -> Scene {
        let object = |id: &str, kind: &str, z, x, props| {
            json!({
                "id": id, "type": kind, "z": z, "rev": 7,
                "frame": {"x": x, "y": 50, "w": 80, "h": 60}, "props": props,
            })
        };
        let snapshot = json!({
            "board": "brd_edit", "root": "/edit", "revision": revision,
            "objects": [
                object("grp_outer", "group", 1, 50, json!({"members": ["grp_inner", "obj_note"]})),
                object("grp_inner", "group", 2, 80, json!({"members": ["obj_note", "obj_term"]})),
                object("obj_note", "note", 3, 100, json!({})),
                object("obj_term", "terminal", 4, 200, json!({})),
                object("obj_other_term", "terminal", 5, 300, json!({})),
                object("obj_arrow", "arrow", 6, 400, json!({
                    "from": {"point": [400, 50]}, "to": {"point": [480, 110]},
                })),
            ],
        });
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    #[test]
    fn stacking_keeps_tied_members_in_id_order_and_moves_each_member_once() {
        let mut scene = many(17);
        scene.opening = Some("opening".into());
        scene.objects.iter_mut().find(|o| o.id == "obj_term").unwrap().z = 3.;
        scene.objects.reverse();
        let mut selected = Selection::default();
        selected.replace(["obj_note", "grp_inner", "grp_outer"].into_iter());

        for (front, expected) in [
            (true, [("obj_term", 8), ("obj_note", 7)]),
            (false, [("obj_note", -1), ("obj_term", 0)]),
        ] {
            let edit = Edits::default().restack(&scene, &selected, front).unwrap().unwrap();
            let EditAction::Restack(layers) = edit.action else { panic!("expected stacking") };
            assert_eq!(
                layers.iter().map(|(id, _, z)| (id.as_str(), *z)).collect::<Vec<_>>(),
                expected,
            );
        }
    }

    #[test]
    fn stacking_sends_nothing_for_an_empty_or_read_only_selection() {
        let mut edits = Edits::default();
        let mut board = many(17);
        let mut selected = Selection::default();
        selected.select("obj_note");
        assert!(edits.restack(&board, &selected, true).is_err());
        board.opening = Some("opening".into());
        board.closed = true;
        assert!(edits.restack(&board, &selected, true).is_err());
        board.closed = false;
        selected.clear();
        assert!(edits.restack(&board, &selected, true).unwrap().is_none());
        selected.select("missing");
        assert!(edits.restack(&board, &selected, true).unwrap().is_none());
        assert!(edits.replay(board.epoch, Replay::Undo, Some(&board)).is_none());
    }

    #[test]
    fn replay_uses_the_edit_step_that_lands_after_the_keypress() {
        let mut edits = Edits::default();
        let board = scene(3, true);
        let edit = edits.author(3, EditAction::Note {
            id: "obj_note".into(), rev: 1, title: Some("New title".into()), markdown: None,
        });
        edits.queue_replay(Replay::Undo);
        edits.finish(Ok(EditOutcome::Updated));
        let undo = edits.next_queued_edit(&board).unwrap();
        assert_eq!((undo.action, undo.step), (EditAction::Undo, edit.step));

        edits.queue_replay(Replay::Redo);
        edits.queue_replay(Replay::Undo);
        edits.finish(Ok(EditOutcome::Replayed {
            step: Some(edit.step), pushed: true, retired: false, kept: false,
        }));
        let redo = edits.next_queued_edit(&board).unwrap();
        assert_eq!((redo.action, redo.step), (EditAction::Redo, edit.step));

        edits.finish(Ok(EditOutcome::Replayed {
            step: Some(edit.step), pushed: true, retired: false, kept: false,
        }));
        let undo_again = edits.next_queued_edit(&board).unwrap();
        assert_eq!((undo_again.action, undo_again.step), (EditAction::Undo, edit.step));

        edits.queue_replay(Replay::Redo);
        edits.reset("Board switched");
        assert!(edits.next_queued_edit(&board).is_none());
    }

    /// The host's reply to an undo or redo of the board's latest change.
    fn replayed(did: &str, by: Option<&str>, ends: &[&str]) -> Result<EditOutcome, TransportError> {
        Ok(EditOutcome::Latest(Some(LatestReplay {
            at: 7, did: did.into(), by: by.map(Into::into), kept: 0, ends: ends.iter().map(|&id| id.into()).collect(),
        })))
    }

    #[test]
    fn a_host_with_the_boards_history_takes_back_anyones_latest_change_and_the_window_says_whose() {
        let mut board = scene(3, true);
        board.shared_undo = true;
        let mut edits = Edits::default();
        edits.install(&board);
        let latest = |redo, ends: &[&str]| EditAction::Latest(LatestChange {
            redo, after: 0, until: None, ends: ends.iter().map(|&id| id.into()).collect(),
        });

        let edit = edits.author(board.epoch, EditAction::Delete { id: "obj_note".into() });
        // Pressed while the window's own edit is still on its way.
        edits.queue_replay(Replay::Undo);
        edits.queue_replay(Replay::Undo);
        edits.finish(Ok(EditOutcome::Updated));
        let undo = edits.next_queued_edit(&board).unwrap();
        assert_eq!((&undo.action, &undo.viewer), (&latest(false, &[]), &edit.viewer));
        edits.finish(replayed("moved 3 tiles", Some("api"), &[]));
        assert_eq!(edits.notice.as_deref(), Some("Undid: api moved 3 tiles"));
        assert_eq!(edits.next_queued_edit(&board).unwrap().action, latest(false, &[]));
        edits.finish(replayed("deleted a note", None, &[]));
        assert_eq!(edits.notice.as_deref(), Some("Undid: deleted a note"));
        edits.queue_replay(Replay::Redo);
        assert_eq!(edits.next_queued_edit(&board).unwrap().action, latest(true, &[]));
        edits.finish(replayed("deleted a note", None, &[]));
        assert_eq!(edits.notice.as_deref(), Some("Redid: deleted a note"));

        // Nobody has asked yet whether a terminal may end, so nothing more is undone either.
        edits.queue_replay(Replay::Undo);
        edits.queue_replay(Replay::Undo);
        edits.next_queued_edit(&board).unwrap();
        let ends = edits.finish(replayed("created a terminal", Some("api"), &["obj_worker"]));
        assert_eq!(ends, Finished::Ends { direction: Replay::Undo, at: 7, terminals: vec!["obj_worker".into()] });
        assert!(edits.notice.is_none() && edits.next_queued_edit(&board).is_none());
        // The answer is about that change alone: with another one before it, nothing is undone.
        edits.replay_ending(Replay::Undo, 7, vec!["obj_worker".into()]);
        assert_eq!(edits.next_queued_edit(&board).unwrap().action,
            EditAction::Latest(LatestChange { redo: false, after: 6, until: Some(7), ends: vec!["obj_worker".into()] }));
        edits.finish(Ok(EditOutcome::Latest(None)));
        assert_eq!(edits.notice.as_deref(), Some(NEWER_KEPT));
        assert!(edits.next_queued_edit(&board).is_none());

        edits.queue_replay(Replay::Undo);
        assert_eq!(edits.next_queued_edit(&board).unwrap().action, latest(false, &[]));
        edits.finish(Ok(EditOutcome::Latest(None)));
        assert!(edits.next_queued_edit(&board).is_none());
        assert_eq!(edits.notice.as_deref(), Some("Nothing to undo."));

        // After a reconnect the changes from before are still this window's.
        edits.reset("Disconnected");
        let later = edits.author(board.epoch, EditAction::Delete { id: "obj_note".into() });
        assert_eq!(later.viewer, edit.viewer);
        assert!(later.step > undo.step);
    }

    #[test]
    fn strokes_wait_in_order_and_refusal_does_not_drop_the_tail() {
        let board = scene(1, true);
        let mut edits = Edits::default();
        let stroke = |x| Freehand::new([x, 20.]).stroke(Camera::default(), DrawingStyle::default());
        close(&mut edits, &board, &["obj_note"]).unwrap();
        edits.queue_ink(stroke(10.));
        edits.queue_ink(stroke(30.));
        assert!(edits.next_queued_edit(&board).is_none());
        assert_eq!(edits.ink_previews().count(), 2);
        edits.finish(Ok(EditOutcome::Deleted));
        assert_eq!(edits.next_queued_edit(&board).unwrap().action, stroke(10.).action());
        assert_eq!(edits.ink_previews().count(), 2);
        assert_eq!(edits.finish(Err(TransportError::Unsent)), Finished::Edit);
        assert_eq!(edits.next_queued_edit(&board).unwrap().action, stroke(30.).action());
        assert_eq!(edits.finish(Ok(EditOutcome::Created("obj_stroke".into()))), Finished::Edit);
        assert_eq!(edits.stroke_notice.as_deref(), Some("Stroke not saved."));
        assert_eq!(edits.ink_previews().count(), 0);
    }

    #[test]
    fn link_loss_reports_both_an_unknown_delete_and_the_unsent_stroke() {
        let board = scene(1, true);
        for received_verdict in [false, true] {
            let mut edits = Edits::default();
            close(&mut edits, &board, &["obj_note"]).unwrap();
            edits.queue_ink(Freehand::new([10., 20.]).stroke(Camera::default(), DrawingStyle::default()));
            if received_verdict {
                edits.finish(Err(TransportError::Unconfirmed));
            }
            edits.reset("Disconnected");
            assert_eq!(edits.footer_notice().as_deref(), Some(
                "Pending edit outcome unknown. · Queued strokes not saved."
            ));
            assert!(edits.next_queued_edit(&board).is_none());
        }
    }

    #[test]
    fn replay_restyles_only_objects_with_the_expected_value() {
        let rects = |changed, untouched, revision| {
            let objects = [("obj_changed", changed), ("obj_untouched", untouched)].map(|(id, props)| json!({
                "id": id, "type": "shape", "z": 1, "rev": revision,
                "frame": {"x": 0, "y": 0, "w": 80, "h": 60}, "props": props,
            }));
            Scene::from_snapshot(serde_json::from_str(&json!({
                "board": "brd_restyle", "opening": "open_restyle", "root": "/edit",
                "revision": revision, "objects": objects,
            }).to_string()).unwrap())
        };
        let initial = || json!({"kind": "rect"});
        for (change, applied, outside, original) in [
            (
                DrawingChange::Color(easl_desktop::DrawingColor::Blue),
                json!({"kind": "rect", "color": "blue"}),
                json!({"kind": "rect", "color": "green"}),
                DrawingChange::Color(easl_desktop::DrawingColor::Default),
            ),
            (
                DrawingChange::Fill(easl_desktop::Fill::Solid),
                json!({"kind": "rect", "fill": "solid"}),
                json!({"kind": "rect", "fill": "semi"}),
                DrawingChange::Fill(easl_desktop::Fill::None),
            ),
        ] {
            let mut edits = Edits::default();
            let mut selection = Selection::default();
            selection.toggle("obj_changed");
            selection.toggle("obj_untouched");
            let first = rects(initial(), initial(), 1);
            edits.queue_style(&selection, change);
            edits.next_queued_edit(&first).unwrap();
            edits.finish(Ok(EditOutcome::Updated));

            let conflict = rects(outside, applied, 2);
            let undo = edits.replay(conflict.epoch, Replay::Undo, Some(&conflict)).unwrap();
            assert_eq!(undo.action, EditAction::Batch { rev: 2, edit: BatchEdit::Restyle {
                changes: vec![("obj_untouched".into(), 2, original)],
            } });
            edits.finish(Ok(EditOutcome::Updated));
            assert_eq!(edits.notice.as_deref(), Some("Undone. Skipped 1 changed on the host."));

            let backed_out = rects(initial(), initial(), 3);
            let redo = edits.replay(backed_out.epoch, Replay::Redo, Some(&backed_out)).unwrap();
            assert_eq!(redo.action, EditAction::Batch { rev: 3, edit: BatchEdit::Restyle {
                changes: vec![("obj_untouched".into(), 3, change)],
            } });
        }
    }

    #[test]
    fn content_zoom_steps_within_its_limits_and_undo_goes_back_to_each_tiles_own() {
        let board = |note: serde_json::Value, revision: u64| {
            let objects = [("obj_note", "note", note), ("obj_terminal", "terminal", json!({})), ("obj_shape", "shape", json!({"kind": "rect"}))]
                .map(|(id, kind, props)| json!({
                    "id": id, "type": kind, "z": 1, "rev": revision,
                    "frame": {"x": 0, "y": 0, "w": 80, "h": 60}, "props": props,
                }));
            Scene::from_snapshot(serde_json::from_str(&json!({
                "board": "brd_zoom", "opening": "open_zoom", "root": "/edit", "revision": revision, "objects": objects,
            }).to_string()).unwrap())
        };
        let mut selection = Selection::default();
        for id in ["obj_note", "obj_terminal", "obj_shape"] {
            selection.toggle(id);
        }
        let changes = |edit: Edit| match edit.action {
            EditAction::Batch { edit: BatchEdit::Restyle { changes }, .. } => {
                changes.into_iter().map(|(id, _, change)| (id, change)).collect::<Vec<_>>()
            }
            other => panic!("{other:?}"),
        };
        let mut edits = Edits::default();
        // Between two levels, In goes to the next one up. A shape without a text size stays.
        let first = board(json!({"markdown": "a", "zoom": 1.3}), 1);
        edits.queue_zoom(&selection, ContentZoom::In);
        assert_eq!(changes(edits.next_queued_edit(&first).unwrap()), [
            ("obj_note".to_owned(), DrawingChange::Zoom(1500)), ("obj_terminal".to_owned(), DrawingChange::Zoom(1100)),
        ]);
        edits.finish(Ok(EditOutcome::Updated));
        let zoomed = board(json!({"markdown": "a", "zoom": 1.5}), 2);
        let undo = edits.replay(first.epoch, Replay::Undo, Some(&zoomed)).unwrap();
        assert_eq!(changes(undo), [("obj_note".to_owned(), DrawingChange::Zoom(1300))]);
        edits.finish(Ok(EditOutcome::Updated));

        for (zoom, step) in [(8., ContentZoom::In), (0.25, ContentZoom::Out), (1.5, ContentZoom::To(1500))] {
            let mut note = Selection::default();
            note.select("obj_note");
            edits.queue_zoom(&note, step);
            assert!(edits.next_queued_edit(&board(json!({"markdown": "a", "zoom": zoom}), 3)).is_none());
        }
    }

    #[test]
    fn a_wheel_that_showed_many_levels_saves_the_last_as_one_step() {
        let board = |zoom: f64, size: f64, revision: u64| {
            let objects = [("obj_note", "note", json!({"markdown": "a", "zoom": zoom})), ("obj_text", "shape", json!({"kind": "text", "text": "a", "textSize": size}))]
                .map(|(id, kind, props)| json!({
                    "id": id, "type": kind, "z": 1, "rev": revision,
                    "frame": {"x": 10, "y": 20, "w": 80. * size, "h": 60. * size}, "props": props,
                }));
            Scene::from_snapshot(serde_json::from_str(&json!({
                "board": "brd_zoom", "opening": "open_zoom", "root": "/edit", "revision": revision, "objects": objects,
            }).to_string()).unwrap())
        };
        let changes = |edit: Edit| match edit.action {
            EditAction::Batch { edit: BatchEdit::Restyle { changes }, .. } => {
                changes.into_iter().map(|(_, _, change)| change).collect::<Vec<_>>()
            }
            other => panic!("{other:?}"),
        };
        let mut scene = board(1.3, 1., 1);
        let mut edits = Edits::default();
        for (id, level, before, after) in [
            ("obj_note", 1.87, DrawingChange::Zoom(1300), DrawingChange::Zoom(1870)),
            (
                "obj_text", 2., DrawingChange::TextSize(1000, Frame { x: 10., y: 20., w: 80., h: 60. }),
                DrawingChange::TextSize(2000, Frame { x: 10., y: 20., w: 160., h: 120. }),
            ),
        ] {
            let object = scene.objects.iter_mut().find(|object| object.id == id).unwrap();
            for shown in [1.4, 3., level] {
                object.show_level(Some(shown));
                assert_eq!(object.level(), Some(shown));
            }
            let mut tile = Selection::default();
            tile.select(id);
            edits.queue_zoom(&tile, ContentZoom::To((level * 1000.) as u32));
            assert!(edits.zooming());
            assert_eq!(changes(edits.next_queued_edit(&scene).unwrap()), [after]);
            assert!(edits.zooming());
            edits.finish(Ok(EditOutcome::Updated));
            assert!(!edits.zooming());

            let zoomed = if id == "obj_note" { board(1.87, 1., 2) } else { board(1.3, 2., 2) };
            let undo = edits.replay(scene.epoch, Replay::Undo, Some(&zoomed)).unwrap();
            assert_eq!(changes(undo), [before]);
            edits.finish(Ok(EditOutcome::Updated));
        }
        let text = scene.objects.iter_mut().find(|object| object.id == "obj_text").unwrap();
        text.show_level(None);
        assert_eq!((text.level(), text.frame), (Some(1.), Frame { x: 10., y: 20., w: 80., h: 60. }));
    }

    #[test]
    fn a_restyle_queued_before_a_stroke_refusal_does_not_dismiss_it() {
        let snapshot = json!({
            "board": "brd_edit", "root": "/edit", "revision": 1, "opening": "open_edit", "objects": [{
                "id": "obj_rect", "type": "shape", "z": 1, "rev": 1,
                "frame": {"x": 100, "y": 50, "w": 80, "h": 60}, "props": {"kind": "rect"},
            }],
        });
        let board = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let mut selected = Selection::default();
        selected.select("obj_rect");
        let mut edits = Edits::default();
        for x in [10., 30.] {
            edits.queue_ink(Freehand::new([x, 20.]).stroke(Camera::default(), DrawingStyle::default()));
        }
        edits.next_queued_edit(&board).unwrap();
        let color = DrawingChange::Color(easl_desktop::DrawingColor::Blue);
        edits.queue_style(&selected, color);
        edits.finish(Ok(EditOutcome::Created("obj_stroke".into())));
        edits.next_queued_edit(&board).unwrap();
        edits.finish(Err(TransportError::Unsent));
        edits.queue_style(&selected, DrawingChange::Color(easl_desktop::DrawingColor::Green));

        for expected_notice in [Some("Stroke not saved."), None] {
            let edit = edits.next_queued_edit(&board).unwrap();
            assert!(matches!(edit.action, EditAction::Batch { edit: BatchEdit::Restyle { .. }, .. }));
            edits.finish(Ok(EditOutcome::Updated));
            assert_eq!(edits.notice.as_deref(), Some("Drawing style updated."));
            assert_eq!(edits.stroke_notice.as_deref(), expected_notice);
        }
    }

    #[test]
    fn stroke_failure_expires_on_a_successful_move_or_undo() {
        let board = scene(1, true);
        let mut edits = Edits::default();
        let refuse_stroke = |edits: &mut Edits| {
            let stroke = Freehand::new([10., 20.]).stroke(Camera::default(), DrawingStyle::default());
            edits.queue_ink(stroke);
            edits.next_queued_edit(&board).unwrap();
            edits.finish(Err(TransportError::Unsent));
        };
        let move_note = |edits: &mut Edits| {
            let mut gesture = start(&board, None);
            gesture.motion([120., 65.]);
            edits.frame(board.epoch, gesture).unwrap()
        };

        refuse_stroke(&mut edits);
        move_note(&mut edits);
        edits.finish(Err(TransportError::Unsent));
        assert_eq!(edits.stroke_notice.as_deref(), Some("Stroke not saved."));

        let moved = move_note(&mut edits);
        edits.finish(Ok(EditOutcome::Updated));
        assert_eq!(edits.stroke_notice, None);
        assert_eq!(edits.notice.as_deref(), Some("Moved."));

        refuse_stroke(&mut edits);
        edits.replay(board.epoch, Replay::Undo, Some(&board)).unwrap();
        edits.finish(Ok(EditOutcome::Replayed {
            step: Some(moved.step), pushed: true, retired: false, kept: false,
        }));
        assert_eq!(edits.stroke_notice, None);
        assert_eq!(edits.notice.as_deref(), Some("Undone."));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stacking_menu_works_without_taking_the_terminal_keys() {
        use super::super::{Action, app_menu::Invoke, tests::with_keyboard_board};
        use easl_desktop::{Follower, Link};

        with_keyboard_board(json!([{
            "id": "obj_term", "type": "terminal", "z": 0, "rev": 1,
            "frame": {"x": 0, "y": 0, "w": 300, "h": 170}, "props": {},
        }]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let mut follower = Follower::new(Link::Socket("/fixture/host.sock".into()));
                let (_updates, host, _answers, _worker) = follower.connect(viewer.target.clone());
                viewer.host = Some(host);
                viewer.selection.select("obj_term");
                viewer.terminals.focus("obj_term".into());
                for action in [Action::BringToFront, Action::SendToBack] {
                    viewer.app_action(action, window, cx);
                    assert!(!viewer.edits.busy());
                    viewer.menu_invoke(&Invoke(action), window, cx);
                    assert!(viewer.edits.busy());
                    assert_eq!(viewer.terminals.typing(), Some("obj_term"));
                    viewer.edits.finish(Ok(EditOutcome::Restacked { disconnected: false }));
                }
            }).unwrap();
        });
    }

    #[test]
    fn partial_stacking_keeps_undo_only_in_its_opening() {
        for (disconnected, same_opening) in [(false, true), (true, true), (true, false)] {
            let mut scene = many(17);
            scene.opening = Some("opening".into());
            let mut edits = Edits::default();
            let mut selected = Selection::default();
            selected.replace(["obj_note", "obj_term"].into_iter());
            let edit = edits.restack(&scene, &selected, true).unwrap().unwrap();
            let cause = if disconnected {
                TransportError::Unconfirmed
            } else {
                TransportError::Server { code: "conflict".into(), message: "Object changed".into() }
            };
            edits.finish(Err(TransportError::PartialRestack {
                source: Box::new(cause),
                disconnected,
            }));
            if disconnected {
                edits.reset("Disconnected");
                edits.reset("Connection changed");
                scene.epoch += 1;
            }
            if !same_opening {
                scene.opening = Some("reopened".into());
            }
            edits.install(&scene);
            if same_opening {
                let undo = edits.replay(scene.epoch, Replay::Undo, Some(&scene)).unwrap();
                assert_eq!(
                    (undo.epoch, undo.viewer, undo.step),
                    (scene.epoch, edit.viewer, edit.step),
                );
            } else {
                assert!(edits.replay(scene.epoch, Replay::Undo, Some(&scene)).is_none());
            }
        }
    }

    #[test]
    fn clicking_replaces_shift_toggles_and_removed_ids_leave_the_selection() {
        let mut selection = Selection::default();
        selection.select("obj_note");
        selection.toggle("obj_term");
        assert!(selection.contains("obj_note") && selection.contains("obj_term"));
        selection.toggle("obj_note");
        assert_eq!(selection.single(), Some("obj_term"));
        selection.toggle("obj_note");
        selection.select("obj_note");
        assert_eq!(selection.single(), Some("obj_note"));
        assert!(!selection.contains("obj_term"));

        selection.toggle("obj_term");
        selection.install(&scene(8, true));
        assert_eq!(selection.single(), Some("obj_note"));
        selection.install(&scene(9, false));
        assert_eq!(selection.len(), 0);
    }

    #[test]
    fn dragging_a_selected_group_and_member_translates_shared_descendants_once() {
        let scene = many(17);
        let mut selection = Selection::default();
        selection.replace(["grp_outer", "obj_note"].into_iter());
        let group = scene.object("grp_outer").unwrap();
        let start = || Gesture::multi(&scene, &selection, group, [100., 50.], 0.5);
        let mut tap = start();
        tap.motion([103., 52.]);
        assert_eq!(tap.clicked(), Some("grp_outer"));
        assert!(Edits::default().frame(1, tap).is_none());

        let mut gesture = start();
        gesture.motion([104., 56.]);
        for id in ["grp_outer", "grp_inner", "obj_note", "obj_term"] {
            let object = scene.object(id).unwrap();
            let shown = gesture.shown(object, object.frame);
            assert_eq!(
                (shown.x - object.frame.x, shown.y - object.frame.y),
                (8., 12.),
                "{id}"
            );
        }
        let other = scene.object("obj_other_term").unwrap();
        assert_eq!(gesture.shown(other, other.frame), other.frame);
        assert_eq!(gesture.clicked(), None);
        assert_eq!(
            Edits::default().frame(1, gesture).unwrap().action,
            EditAction::Batch {
                rev: 17,
                edit: BatchEdit::Move {
                    ids: vec!["grp_outer".into(), "obj_note".into()],
                    dx: 8.,
                    dy: 12.
                }
            }
        );

        let mut back = start();
        back.motion([104., 50.]);
        back.motion([100., 50.]);
        assert_eq!(
            back.clicked(),
            None,
            "a drag back to the start isn't a plain click"
        );
        assert!(Edits::default().frame(1, back).is_none());
    }

    #[test]
    fn a_selected_free_arrow_moves_with_the_selection_in_one_step_and_a_bound_one_follows_its_ends()
    {
        let object = |id: &str, kind: &str, z, frame: [i32; 4], props| {
            let [x, y, w, h] = frame;
            json!({
                "id": id, "type": kind, "z": z, "rev": 3,
                "frame": {"x": x, "y": y, "w": w, "h": h}, "props": props,
            })
        };
        let snapshot = json!({
            "board": "brd_edit", "root": "/edit", "revision": 21,
            "objects": [
                object("grp_arrows", "group", 1, [380, 30, 140, 100],
                       json!({"members": ["obj_free", "obj_bound"]})),
                object("obj_note", "note", 2, [100, 50, 80, 60], json!({})),
                object("obj_term", "terminal", 3, [260, 50, 80, 60], json!({})),
                object("obj_free", "arrow", 4, [400, 50, 80, 60], json!({
                    "from": {"point": [400, 50]}, "to": {"point": [480, 110]},
                })),
                object("obj_bound", "arrow", 5, [186, 74, 68, 12], json!({
                    "from": {"object": "obj_note"}, "to": {"object": "obj_term"},
                })),
                object("obj_half", "arrow", 6, [186, 110, 120, 40], json!({
                    "from": {"object": "obj_note"}, "to": {"point": [300, 150]},
                })),
            ],
        });
        let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let get = |id| scene.object(id).unwrap();
        assert!(movable(get("obj_free")) && !resizable(get("obj_free")));
        assert!(!movable(get("obj_bound")) && !movable(get("obj_half")));

        let mut selection = Selection::default();
        selection.replace(["obj_note", "obj_free", "obj_bound", "obj_half"].into_iter());
        let mut gesture = Gesture::multi(&scene, &selection, get("obj_note"), [100., 50.], 0.5);
        gesture.motion([104., 56.]);
        let moved = |moves: Moves<'_>, id| {
            let object = get(id);
            let shown = moves.shown(object, object.frame);
            (shown.x - object.frame.x, shown.y - object.frame.y)
        };
        // The preview moves what the host moves: the free arrow whole, and no bound end.
        assert_eq!(moved(gesture.preview().unwrap(), "obj_note"), (8., 12.));
        assert_eq!(moved(gesture.preview().unwrap(), "obj_free"), (8., 12.));
        assert_eq!(moved(gesture.preview().unwrap(), "obj_bound"), (0., 0.));
        assert_eq!(moved(gesture.preview().unwrap(), "obj_half"), (0., 0.));
        let mut edits = Edits::default();
        let edit = edits.frame(1, gesture).unwrap();
        assert_eq!(
            edit.action,
            EditAction::Batch {
                rev: 21,
                edit: BatchEdit::Move {
                    ids: vec!["obj_note".into(), "obj_free".into()],
                    dx: 8.,
                    dy: 12.
                }
            }
        );
        assert_eq!(
            moved(edits.preview().unwrap(), "obj_free"),
            (8., 12.),
            "the preview holds until the host's snapshot"
        );
        assert_eq!(edits.finish(Ok(EditOutcome::Updated)), Finished::Edit);
        let undo = edits.replay(1, Replay::Undo, None).unwrap();
        assert_eq!((undo.action, undo.step), (EditAction::Undo, edit.step));

        // A group carries its free arrow, and its bound one follows the ends.
        let mut group = Gesture::new(&scene, get("grp_arrows"), [400., 40.], 1., None);
        group.motion([410., 45.]);
        assert_eq!(moved(group.preview().unwrap(), "obj_free"), (10., 5.));
        assert_eq!(moved(group.preview().unwrap(), "obj_bound"), (0., 0.));
    }

    /// The board with its note at `x`.
    fn with_note(revision: u64, x: f64) -> Scene {
        let mut scene = many(revision);
        scene.objects.iter_mut().find(|object| object.id == "obj_note").unwrap().frame.x = x;
        scene
    }

    fn conflict() -> TransportError {
        TransportError::Server { code: "conflict".into(), message: "it has revision 18, not 17".into() }
    }

    #[test]
    fn a_drag_waits_for_the_edit_before_it_and_goes_on_from_the_board_that_others_change() {
        let (scene, mut selection) = (many(17), Selection::default());
        selection.replace(["obj_note", "obj_term"].into_iter());
        let mut edits = Edits::default();
        let waits = edits.author(1, EditAction::Delete { id: "obj_arrow".into() });
        let note = scene.object("obj_note").unwrap();
        let mut drag = Drag::Object(Gesture::multi(&scene, &selection, note, [100., 50.], 1.));
        // An agent writes to the board while the button is down.
        let next = many(18);
        edits.install(&next);
        edits.rebase(&mut drag, &next).unwrap();
        let Drag::Object(mut gesture) = drag else { unreachable!() };
        gesture.motion([110., 60.]);
        edits.queue_move(gesture);
        let x = |edits: &Edits| edits.preview().map(|moves| moves.shown(note, note.frame).x);
        assert!(edits.next_queued_edit(&next).is_none(), "the host does one at a time");
        assert_eq!(x(&edits), Some(110.), "it shows where it was let go");
        edits.finish(Ok(EditOutcome::Deleted));
        let sent = |edits: &mut Edits, scene: &Scene| edits.next_queued_edit(scene).map(|edit| match edit.action {
            EditAction::Batch { rev, edit: BatchEdit::Move { dx, dy, ids } } => (edit.step, rev, dx, dy, ids.len()),
            action => panic!("{action:?}"),
        });
        assert_eq!(sent(&mut edits, &next), Some((waits.step + 1, 18, 10., 10., 2)));

        // The host has a newer board, which comes before its answer: the same move goes from there.
        let newer = many(19);
        edits.install(&newer);
        edits.finish(Err(conflict()));
        assert_eq!(x(&edits), Some(110.));
        assert!(edits.notice.is_none());
        assert_eq!(sent(&mut edits, &newer), Some((waits.step + 2, 19, 10., 10., 2)));
        let mut moved = with_note(20, 110.);
        edits.install(&moved);
        assert!(edits.preview().is_some(), "someone else moved it");
        moved.objects.iter_mut().find(|object| object.id == "obj_note").unwrap().frame.y += 10.;
        edits.install(&moved);
        assert!(edits.preview().is_none(), "the board has it");
        edits.finish(Ok(EditOutcome::Updated));
        assert!(edits.next_queued_edit(&many(20)).is_none());
    }

    #[test]
    fn an_undo_goes_with_the_move_that_it_was_for() {
        let (scene, mut selection) = (many(17), Selection::default());
        selection.select("obj_term");
        let mut gone = many(18);
        gone.objects.retain(|object| object.id != "obj_note");
        for (more, undone) in [(false, 0), (true, 1)] {
            let mut edits = Edits::default();
            let _ = edits.author(1, EditAction::Delete { id: "obj_arrow".into() });
            let mut gesture = Gesture::new(&scene, scene.object("obj_note").unwrap(), [0., 0.], 1., None);
            gesture.motion([20., 0.]);
            edits.queue_move(gesture);
            if more {
                edits.queue_zoom(&selection, ContentZoom::In);
            }
            edits.queue_replay(Replay::Undo);
            edits.install(&gone);
            assert_eq!(edits.queued.iter().filter(|(edit, _)| matches!(edit, QueuedEdit::Replay(_))).count(), undone);
            assert!(edits.notice.is_some());
        }
    }

    #[test]
    fn an_edit_of_an_older_board_is_made_again_on_the_newer_one() {
        let (scene, mut selection) = (many(17), Selection::default());
        selection.select("obj_note");
        let mut edits = Edits::default();
        edits.queue_zoom(&selection, ContentZoom::In);
        for revision in 17..17 + u64::from(TRIES) {
            let edit = edits.next_queued_edit(&many(revision)).unwrap();
            assert!(matches!(edit.action, EditAction::Batch { rev, edit: BatchEdit::Restyle { .. } } if rev == revision));
            edits.install(&many(revision + 1));
            edits.finish(Err(conflict()));
            assert!(edits.zooming() && edits.notice.is_none());
        }
        // It ends some time.
        edits.next_queued_edit(&many(40)).unwrap();
        edits.install(&many(41));
        edits.finish(Err(conflict()));
        assert!(!edits.zooming() && edits.notice.is_some());

        // Not what is refused for another reason, on the same board.
        edits.queue_zoom(&selection, ContentZoom::In);
        edits.next_queued_edit(&many(41)).unwrap();
        edits.finish(Err(conflict()));
        assert!(!edits.zooming() && edits.notice.is_some());
        edits.queue_close(vec!["obj_term".into()], Closed { next_to: None, typing: false });
        edits.next_queued_edit(&scene).unwrap();
        edits.finish(Err(conflict()));
        assert!(!edits.waiting() && edits.notice.is_some());
    }

    #[test]
    fn a_tile_that_is_dragged_again_goes_on_from_where_it_shows() {
        let scene = many(17);
        let note = scene.object("obj_note").unwrap();
        let mut edits = Edits::default();
        let drag = |edits: &Edits, by: f64| {
            let mut gesture = Gesture::new(&scene, note, [0., 0.], 1., None).after(edits.preview(), note);
            gesture.motion([by, 0.]);
            gesture
        };
        let to = |edit: Option<Edit>| match edit.unwrap().action {
            EditAction::Frame { rev: None, frame, .. } => frame.x,
            action => panic!("{action:?}"),
        };
        edits.queue_move(drag(&edits, 10.));
        assert_eq!(to(edits.next_queued_edit(&scene)), 110.);
        edits.queue_move(drag(&edits, 20.));
        assert_eq!(edits.preview().unwrap().shown(note, note.frame).x, 130.);
        // The first one is on the board before the host says so.
        let moved = with_note(18, 110.);
        edits.install(&moved);
        assert_eq!(edits.preview().unwrap().shown(note, moved.object("obj_note").unwrap().frame).x, 130.);
        edits.finish(Ok(EditOutcome::Updated));
        assert_eq!(to(edits.next_queued_edit(&moved)), 130.);

        // The link ends before the host answers. What the board has when it comes back tells.
        for (x, again) in [(110., Some(130.)), (130., None)] {
            let mut edits = Edits::default();
            edits.install(&moved);
            let note = moved.object("obj_note").unwrap();
            let mut gesture = Gesture::new(&moved, note, [0., 0.], 1., None);
            gesture.motion([20., 0.]);
            edits.queue_move(gesture);
            edits.next_queued_edit(&moved).unwrap();
            edits.pause("Disconnected");
            assert!(edits.notice.is_none() && edits.preview().is_some());
            let back = with_note(30, x);
            edits.install(&back);
            assert_eq!(edits.next_queued_edit(&back).map(|edit| to(Some(edit))), again);
        }
    }

    #[test]
    fn a_move_of_what_somebody_deletes_ends_and_says_so() {
        let mut scene = many(17);
        let note = scene.object("obj_note").unwrap();
        let mut gesture = Gesture::new(&scene, note, [0., 0.], 1., None);
        gesture.motion([10., 0.]);
        let mut edits = Edits::default();
        edits.author(1, EditAction::Delete { id: "obj_arrow".into() });
        edits.queue_move(gesture);
        scene.objects.retain(|object| object.id != "obj_note");
        edits.install(&scene);
        edits.finish(Ok(EditOutcome::Deleted));
        assert!(edits.next_queued_edit(&scene).is_none() && edits.preview().is_none());

        let mut drag = Drag::Object(Gesture::new(&many(17), many(17).object("obj_note").unwrap(), [0., 0.], 1., None));
        assert!(edits.rebase(&mut drag, &scene).is_err());
    }

    fn close(edits: &mut Edits, scene: &Scene, ids: &[&str]) -> Option<Edit> {
        let after = Closed { next_to: None, typing: false };
        edits.close(scene, ids.iter().map(|&id| id.to_owned()).collect(), after)
    }

    #[test]
    fn a_close_takes_its_terminals_one_by_one_in_one_step_to_undo() {
        let scene = many(17);
        let mut edits = Edits::default();
        let first = close(&mut edits, &scene, &["obj_term", "obj_note", "obj_arrow", "obj_other_term", "obj_gone"]).unwrap();
        assert_eq!(first.action, EditAction::Batch {
            rev: 17,
            edit: BatchEdit::Delete { ids: vec!["obj_note".into(), "obj_arrow".into()] },
        });
        for id in ["obj_other_term", "obj_term"] {
            let next = edits.close_next(&scene).unwrap();
            assert_eq!((next.step, next.action), (first.step, EditAction::Delete { id: id.into() }));
        }
        assert!(edits.close_next(&scene).is_none());
        assert!(matches!(edits.finish(Ok(EditOutcome::Deleted)), Finished::Closed(_)));
        assert_eq!(edits.replay(1, Replay::Undo, None).unwrap().step, first.step);

        // What went before a refusal comes back too.
        let mut edits = Edits::default();
        let first = close(&mut edits, &scene, &["obj_note", "obj_term"]).unwrap();
        assert_eq!(first.action, EditAction::Delete { id: "obj_note".into() });
        edits.close_next(&scene).unwrap();
        edits.finish(Err(TransportError::Server { code: "conflict".into(), message: "restarting".into() }));
        assert_eq!(edits.replay(1, Replay::Undo, None).unwrap().step, first.step);
        assert!(close(&mut Edits::default(), &scene, &["obj_gone"]).is_none());
    }

    #[test]
    fn an_answer_is_undone_in_its_place_unless_the_history_began_anew() {
        let scene = many(17);
        let mut edits = Edits::default();
        let answer = edits.question_step();
        edits.question_landed(&answer);
        let undo = edits.replay(1, Replay::Undo, Some(&scene)).unwrap();
        assert_eq!((undo.viewer, undo.step, undo.action), (answer.viewer, answer.step, EditAction::Undo));

        let mut edits = Edits::default();
        let answer = edits.question_step();
        edits.reset("Disconnected");
        edits.question_landed(&answer);
        assert!(edits.replay(1, Replay::Undo, Some(&scene)).is_none());
    }

    #[test]
    fn group_ignores_groups_and_arrows_but_accepts_terminals_and_ungroup_deletes_only_the_group() {
        let scene = many(17);
        let mut selection = Selection::default();
        selection.replace(["grp_outer", "obj_note", "obj_arrow"].into_iter());
        assert!(GroupCommand::Group.action(&selection, &scene).is_err());
        assert!(GroupCommand::Ungroup.action(&selection, &scene).is_err());
        selection.toggle("obj_term");
        assert_eq!(
            GroupCommand::Group
                .action(&selection, &scene)
                .map(|group| group.action),
            Ok(EditAction::Batch {
                rev: 17,
                edit: BatchEdit::Group {
                    members: vec!["obj_note".into(), "obj_term".into()]
                }
            })
        );
        selection.select("grp_outer");
        let mut edits = Edits::default();
        let ungroup = GroupCommand::Ungroup.action(&selection, &scene).unwrap();
        assert_eq!(
            edits.group(1, ungroup).action,
            EditAction::Batch {
                rev: 17,
                edit: BatchEdit::Delete {
                    ids: vec!["grp_outer".into()]
                }
            }
        );
        let Finished::Ungrouped(selected) = edits.finish(Ok(EditOutcome::Deleted)) else {
            panic!("ungroup did not select the former members");
        };
        assert_eq!(selected.len(), 2);
        assert!(selected.contains("obj_note") && selected.contains("grp_inner"));
    }

    #[test]
    fn accepted_batches_are_single_history_steps_and_a_refused_batch_adds_none() {
        let scene = many(17);
        let mut selection = Selection::default();
        selection.replace(["obj_note", "obj_term"].into_iter());
        let motion = || {
            let mut gesture = Gesture::multi(
                &scene,
                &selection,
                scene.object("obj_note").unwrap(),
                [100., 50.],
                1.,
            );
            gesture.motion([110., 50.]);
            gesture
        };
        let mut edits = Edits::default();
        let moved = edits.frame(1, motion()).unwrap();
        edits.finish(Ok(EditOutcome::Updated));
        close(&mut edits, &scene, &["obj_note"]).unwrap();
        edits.finish(Err(TransportError::Server {
            code: "conflict".into(),
            message: "stale".into(),
        }));
        let group = GroupCommand::Group.action(&selection, &scene).unwrap();
        let grouped = edits.group(1, group);
        assert_eq!(
            edits.finish(Ok(EditOutcome::Created("grp_new".into()))),
            Finished::Grouped("grp_new".into())
        );

        assert_eq!(edits.replay(1, Replay::Undo, None).unwrap().step, grouped.step);
        edits.finish(Ok(EditOutcome::Replayed {
            step: Some(grouped.step),
            pushed: true,
            retired: false,
            kept: false,
        }));
        assert_eq!(edits.replay(1, Replay::Undo, None).unwrap().step, moved.step);
        edits.finish(Ok(EditOutcome::Replayed {
            step: Some(moved.step),
            pushed: true,
            retired: false,
            kept: false,
        }));
        assert!(edits.replay(1, Replay::Undo, None).is_none());
        assert_eq!(edits.replay(1, Replay::Redo, None).unwrap().step, moved.step);
    }

    #[test]
    fn a_click_or_subthreshold_motion_never_becomes_an_edit() {
        let scene = scene(1, true);
        let mut drag = start(&scene, None);
        assert!(!drag.motion([103., 52.]));
        let mut edits = Edits::default();
        assert!(edits.frame(0, drag).is_none());
        let mut drag = start(&scene, None);
        assert!(drag.motion([104., 50.]));
        let preview = drag.shown(&scene.objects[0], drag.frame);
        assert_eq!((preview.x, preview.y), (108., 50.));
        assert!(drag.motion([100., 50.]));
        assert!(edits.frame(0, drag).is_none());
    }

    #[test]
    fn resize_clamps_at_the_opposite_edges_and_keeps_small_objects_small() {
        let scene = scene(1, true);
        let original = scene.objects[0].frame;
        let clamped = Handle(-1, -1).resize(original, [200., 200.]);
        assert_eq!(
            clamped,
            Frame {
                x: 148.,
                y: 86.,
                w: 32.,
                h: 24.
            }
        );
        assert_eq!(
            Handle(1, 0).resize(original, [-200., -200.]),
            Frame { w: 32., ..original }
        );
        let small = Frame {
            w: 12.,
            h: 9.,
            ..original
        };
        assert_eq!(Handle(1, 1).resize(small, [-200., -200.]), small);
        assert_eq!(Handle::at(original, [180., 110.]), Some(Handle(1, 1)));
        assert_eq!(Handle::at(small, [112., 59.]), None);
    }

    #[test]
    fn space_drag_never_picks_an_object_or_handle() {
        assert!(matches!(
            Drag::press(true, [100., 50.], || panic!("canvas pick")),
            Some(Drag::Pan([100., 50.]))
        ));
    }

    #[test]
    fn canceling_discards_a_frame_even_if_the_button_has_not_come_up() {
        let scene = scene(1, true);
        let mut gesture = start(&scene, Some(Handle(1, 1)));
        assert!(gesture.motion([117., 70.]));
        let mut drag = Some(Drag::Object(gesture));
        assert_eq!(Drag::cancel_canvas(&mut drag), Some([117., 70.]));
        assert!(drag.is_none(), "mouse release has no geometry to send");
    }

    #[test]
    fn history_follows_host_receipts_and_only_accepts_successful_frames() {
        let scene = scene(1, true);
        let mut edits = Edits::default();
        let move_once = |edits: &mut Edits, result| {
            let mut gesture = start(&scene, None);
            gesture.motion([120., 65.]);
            let sent = edits.frame(1, gesture).unwrap();
            edits.finish(result);
            sent
        };
        let first = move_once(&mut edits, Ok(EditOutcome::Updated));
        let _ = move_once(&mut edits, Err(TransportError::Unsent));
        let second = move_once(&mut edits, Ok(EditOutcome::Updated));
        let undo = edits.replay(1, Replay::Undo, None).unwrap();
        assert_eq!(undo.step, second.step);
        edits.queue_replay(Replay::Undo);
        edits.finish(Ok(EditOutcome::Replayed {
            step: Some(second.step),
            retired: false,
            pushed: true,
            kept: true,
        }));
        let redo = edits.replay(1, Replay::Redo, None).unwrap();
        assert_eq!(
            (redo.viewer, redo.step),
            (first.viewer.clone(), second.step)
        );
        edits.finish(Ok(EditOutcome::Replayed {
            step: Some(second.step),
            retired: true,
            pushed: false,
            kept: false,
        }));
        assert_eq!(edits.replay(1, Replay::Undo, None).unwrap().step, first.step);
        edits.reset("Disconnected");
        assert!(edits.replay(2, Replay::Undo, None).is_none());
        let reconnected = move_once(&mut edits, Ok(EditOutcome::Updated));
        assert_ne!(reconnected.viewer, first.viewer);
        assert_eq!(reconnected.step, 1);
    }

    #[test]
    fn replay_shortcuts_only_take_the_documented_chords() {
        for (chord, expected) in [
            ("ctrl-z", Some(Replay::Undo)),
            ("cmd-z", Some(Replay::Undo)),
            ("ctrl-shift-z", Some(Replay::Redo)),
            ("cmd-shift-z", Some(Replay::Redo)),
            ("ctrl-y", Some(Replay::Redo)),
            ("cmd-y", None),
            ("z", None),
            ("ctrl-alt-z", None),
        ] {
            assert_eq!(
                Replay::shortcut(&Keystroke::parse(chord).unwrap()),
                expected,
                "{chord}"
            );
        }
    }
}
