use easl_desktop::{
    BoardObject, Edit, EditAction, EditOutcome, Frame, Kind, Scene, ShapeKind, TransportError,
};
use gpui::{Keystroke, SharedString};
use std::{
    collections::{HashMap, VecDeque, hash_map::RandomState},
    hash::BuildHasher,
};

const DRAG_DISTANCE: f64 = 4.;
const HANDLE_HIT: f64 = 5.;
const HANDLE_ROOM: f64 = 28.;
const HISTORY_LIMIT: usize = 200;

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

pub(super) fn movable(object: &BoardObject) -> bool {
    object.kind != Kind::Arrow
        && object
            .shape()
            .is_none_or(|shape| shape.kind != ShapeKind::Ink)
        && object.drawable_frame().is_some()
}

pub(super) fn resizable(object: &BoardObject) -> bool {
    object.kind != Kind::Group && movable(object)
}

pub(super) enum Drag {
    Pan([f64; 2]),
    Object(Gesture),
}

impl Drag {
    pub fn press(
        space: bool,
        at: [f64; 2],
        pick: impl FnOnce() -> Option<Gesture>,
    ) -> Option<Self> {
        if space {
            Some(Self::Pan(at))
        } else {
            pick().map(Self::Object)
        }
    }

    pub fn cancel_object(drag: &mut Option<Self>) -> Option<[f64; 2]> {
        match drag {
            Some(Self::Object(gesture)) => {
                let at = gesture.at;
                *drag = None;
                Some(at)
            }
            _ => None,
        }
    }
}

pub(super) struct Gesture {
    id: String,
    rev: u64,
    frame: Frame,
    start: [f64; 2],
    at: [f64; 2],
    zoom: f64,
    handle: Option<Handle>,
    preview: Option<Frame>,
    crossed: bool,
    // Shared descendants of nested groups translate once, as on the host.
    members: HashMap<String, u64>,
}

impl Gesture {
    pub fn new(
        scene: &Scene,
        object: &BoardObject,
        at: [f64; 2],
        zoom: f64,
        handle: Option<Handle>,
    ) -> Self {
        let mut members = HashMap::new();
        if !object.members().is_empty() {
            let by_id: HashMap<_, _> = scene.on_board().map(|o| (o.id.as_str(), o)).collect();
            let mut groups = vec![object];
            while let Some(group) = groups.pop() {
                for id in group.members() {
                    if id != &object.id
                        && !members.contains_key(id)
                        && let Some(member) = by_id.get(id.as_str())
                    {
                        members.insert(id.clone(), member.rev);
                        if member.kind == Kind::Group {
                            groups.push(member);
                        }
                    }
                }
            }
        }
        Self {
            id: object.id.clone(),
            rev: object.rev,
            frame: object.frame,
            start: at,
            at,
            zoom,
            handle,
            preview: None,
            crossed: false,
            members,
        }
    }

    pub fn motion(&mut self, at: [f64; 2]) -> bool {
        self.at = at;
        let [dx, dy] = [at[0] - self.start[0], at[1] - self.start[1]];
        self.crossed |= dx * dx + dy * dy >= DRAG_DISTANCE * DRAG_DISTANCE;
        let old = self.preview;
        if self.crossed {
            let [dx, dy] = [dx / self.zoom, dy / self.zoom];
            let frame = self.handle.map_or_else(
                || Frame {
                    x: self.frame.x + dx,
                    y: self.frame.y + dy,
                    ..self.frame
                },
                |handle| handle.resize(self.frame, [dx, dy]),
            );
            self.preview = (frame != self.frame).then_some(frame);
        }
        old != self.preview
    }

    pub fn changed(&self, scene: &Scene) -> bool {
        if scene.object(&self.id).is_none_or(|object| {
            object.rev != self.rev || object.archived() || object.frame != self.frame
        }) {
            return true;
        }
        if self.members.is_empty() {
            return false;
        }
        let mut unchanged = 0;
        for member in scene.on_board() {
            if let Some(rev) = self.members.get(&member.id) {
                if *rev != member.rev {
                    return true;
                }
                unchanged += 1;
            }
        }
        unchanged != self.members.len()
    }

    pub fn shown(&self, object: &BoardObject, frame: Frame) -> Frame {
        let Some(preview) = self.preview else {
            return frame;
        };
        if self.id == object.id {
            preview
        } else if object.kind != Kind::Arrow && self.members.contains_key(&object.id) {
            Frame {
                x: frame.x + (preview.x - self.frame.x),
                y: frame.y + (preview.y - self.frame.y),
                ..frame
            }
        } else {
            frame
        }
    }

    pub fn preview(&self) -> Option<&Self> {
        self.preview.map(|_| self)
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
    undo: VecDeque<u64>,
    redo: Vec<u64>,
    pending: Option<Pending>,
    pub notice: Option<SharedString>,
}

struct Pending {
    step: u64,
    action: PendingAction,
}

enum PendingAction {
    Frame(Gesture),
    /// The note editor's new note or text.
    Note,
    Delete,
    Replay(Replay),
}

/// What a finished edit means for the note editor.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Finished {
    /// Not the editor's: a frame, a deletion, or a replay, which only the notice reports.
    Edit,
    /// The editor's write landed: the ID of the note it created, if it created one.
    Saved(Option<String>),
    /// The editor's write did not land, as the notice says.
    Unsaved,
}

impl Edits {
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// The note editor's write is on its way.
    pub fn saving(&self) -> bool {
        matches!(
            self.pending,
            Some(Pending {
                action: PendingAction::Note,
                ..
            })
        )
    }

    pub fn reset(&mut self, reason: &str) {
        if self.pending.take().is_some() {
            self.notice = Some(format!("{reason}. Pending edit outcome unknown.").into());
        }
        self.viewer.clear();
        self.undo.clear();
        self.redo.clear();
        self.next = 0;
    }

    pub fn preview(&self) -> Option<&Gesture> {
        let PendingAction::Frame(gesture) = &self.pending.as_ref()?.action else {
            return None;
        };
        gesture.preview()
    }

    pub fn install(&mut self, scene: &Scene) {
        if let Some(Pending {
            action: PendingAction::Frame(gesture),
            ..
        }) = &mut self.pending
            && gesture.preview.is_some()
            && gesture.changed(scene)
        {
            gesture.preview = None;
        }
    }

    fn request(
        &mut self,
        epoch: u64,
        step: u64,
        action: EditAction,
        pending: PendingAction,
    ) -> Edit {
        if self.viewer.is_empty() {
            self.viewer = format!("vw_{:016x}", RandomState::new().hash_one(()));
        }
        self.pending = Some(Pending {
            step,
            action: pending,
        });
        self.notice = None;
        Edit {
            epoch,
            viewer: self.viewer.clone(),
            step,
            action,
        }
    }

    pub fn frame(&mut self, epoch: u64, gesture: Gesture) -> Option<Edit> {
        let frame = gesture.preview?;
        self.next += 1;
        let action = EditAction::Frame {
            id: gesture.id.clone(),
            rev: gesture.rev,
            frame,
        };
        Some(self.request(epoch, self.next, action, PendingAction::Frame(gesture)))
    }

    /// The note editor's new note or text, or a deletion: a step of its own.
    pub fn author(&mut self, epoch: u64, action: EditAction) -> Edit {
        self.next += 1;
        let pending = if matches!(action, EditAction::Delete { .. }) {
            PendingAction::Delete
        } else {
            PendingAction::Note
        };
        self.request(epoch, self.next, action, pending)
    }

    pub fn replay(&mut self, epoch: u64, direction: Replay) -> Option<Edit> {
        if self.busy() {
            return None;
        }
        let (step, action, empty) = match direction {
            Replay::Undo => (self.undo.back(), EditAction::Undo, "Nothing to undo."),
            Replay::Redo => (self.redo.last(), EditAction::Redo, "Nothing to redo."),
        };
        let Some(&step) = step else {
            self.notice = Some(empty.into());
            return None;
        };
        Some(self.request(epoch, step, action, PendingAction::Replay(direction)))
    }

    fn push_undo(&mut self, step: u64) {
        if self.undo.len() == HISTORY_LIMIT {
            self.undo.pop_front();
        }
        self.undo.push_back(step);
    }

    fn landed(&mut self, step: u64) {
        self.redo.clear();
        self.push_undo(step);
    }

    pub fn finish(&mut self, result: Result<EditOutcome, TransportError>) -> Finished {
        let Some(pending) = self.pending.take() else {
            return Finished::Edit;
        };
        let note = matches!(pending.action, PendingAction::Note);
        let mut saved = None;
        let text = match (pending.action, result) {
            (PendingAction::Frame(gesture), Ok(EditOutcome::Updated)) => {
                self.landed(pending.step);
                if gesture.handle.is_some() {
                    "Resized."
                } else {
                    "Moved."
                }
            }
            (PendingAction::Note, Ok(EditOutcome::Created(id))) => {
                self.landed(pending.step);
                saved = Some(Some(id));
                "Note created."
            }
            (PendingAction::Note, Ok(EditOutcome::Updated)) => {
                self.landed(pending.step);
                saved = Some(None);
                "Note saved."
            }
            (PendingAction::Delete, Ok(EditOutcome::Deleted)) => {
                self.landed(pending.step);
                "Deleted."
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
                match (direction, step, retired) {
                    (Replay::Undo, Some(step), false) => self.undo.retain(|&local| local < step),
                    (Replay::Undo, Some(step), true) => self.undo.retain(|&local| local != step),
                    (Replay::Undo, None, _) => self.undo.clear(),
                    (Replay::Redo, Some(_), _) => {
                        self.redo.pop();
                    }
                    (Replay::Redo, None, _) => self.redo.clear(),
                }
                if let Some(step) = step.filter(|_| pushed && !retired) {
                    match direction {
                        Replay::Undo => self.redo.push(step),
                        Replay::Redo => self.push_undo(step),
                    }
                }
                if retired {
                    "That edit is no longer in host history."
                } else if kept && !pushed {
                    "The host kept newer changes. Nothing was replayed."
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
            (_, Err(TransportError::Unsent)) => "Edit not sent. The board is no longer current.",
            (_, Err(TransportError::Unscoped)) => {
                "Board editing requires a host that reports its opening."
            }
            (_, Err(TransportError::Unconfirmed)) => "Connection lost. Host edit outcome unknown.",
            (_, Err(error)) => {
                self.notice = Some(format!("Host refused edit: {error}").into());
                return if note {
                    Finished::Unsaved
                } else {
                    Finished::Edit
                };
            }
            _ => unreachable!("edit response type follows its request"),
        };
        self.notice = Some(text.into());
        match (note, saved) {
            (false, _) => Finished::Edit,
            (true, Some(created)) => Finished::Saved(created),
            (true, None) => Finished::Unsaved,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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

    fn start(scene: &Scene, handle: Option<Handle>) -> Gesture {
        Gesture::new(scene, &scene.objects[0], [100., 50.], 0.5, handle)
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
        assert_eq!(Drag::cancel_object(&mut drag), Some([117., 70.]));
        assert!(drag.is_none(), "mouse release has no geometry to send");
    }

    #[test]
    fn a_host_revision_or_deletion_invalidates_provisional_geometry() {
        let original = scene(1, true);
        let mut drag = start(&original, None);
        drag.motion([110., 50.]);
        assert!(!drag.changed(&original));
        assert!(drag.changed(&scene(2, true)));
        assert!(drag.changed(&scene(2, false)));
        let mut edits = Edits::default();
        let _ = edits.frame(1, drag).unwrap();
        assert!(edits.preview().is_some());
        edits.install(&scene(2, true));
        assert!(edits.preview().is_none());
        assert!(edits.busy());
        edits.reset("Board closed");
        edits.finish(Ok(EditOutcome::Updated));
        assert!(edits.replay(2, Replay::Undo).is_none());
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
        let undo = edits.replay(1, Replay::Undo).unwrap();
        assert_eq!(undo.step, second.step);
        assert!(edits.replay(1, Replay::Undo).is_none());
        edits.finish(Ok(EditOutcome::Replayed {
            step: Some(second.step),
            retired: false,
            pushed: true,
            kept: true,
        }));
        let redo = edits.replay(1, Replay::Redo).unwrap();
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
        assert_eq!(edits.replay(1, Replay::Undo).unwrap().step, first.step);
        edits.reset("Disconnected");
        assert!(edits.replay(2, Replay::Undo).is_none());
        let reconnected = move_once(&mut edits, Ok(EditOutcome::Updated));
        assert_ne!(reconnected.viewer, first.viewer);
        assert_eq!(reconnected.step, 1);
    }

    #[test]
    fn note_and_delete_steps_join_history_and_only_the_editors_report_to_it() {
        let mut edits = Edits::default();
        let created = edits.author(
            1,
            EditAction::CreateNote {
                frame: Frame {
                    x: 0.,
                    y: 0.,
                    w: 280.,
                    h: 160.,
                },
                title: String::new(),
                markdown: "hi".into(),
            },
        );
        assert!(edits.saving() && edits.replay(1, Replay::Undo).is_none());
        assert_eq!(
            edits.finish(Ok(EditOutcome::Created("obj_new".into()))),
            Finished::Saved(Some("obj_new".into()))
        );
        let note = || EditAction::Note {
            id: "obj_new".into(),
            rev: 1,
            title: None,
            markdown: Some("hi!".into()),
        };
        let _ = edits.author(1, note());
        let conflict = TransportError::Server {
            code: "conflict".into(),
            message: "stale".into(),
        };
        assert_eq!(edits.finish(Err(conflict)), Finished::Unsaved);
        let deleted = edits.author(
            1,
            EditAction::Delete {
                id: "obj_new".into(),
            },
        );
        assert!(edits.busy() && !edits.saving());
        assert_eq!(edits.finish(Ok(EditOutcome::Deleted)), Finished::Edit);
        assert_eq!(edits.notice.as_deref(), Some("Deleted."));
        assert_eq!(edits.replay(1, Replay::Undo).unwrap().step, deleted.step);
        edits.finish(Ok(EditOutcome::Replayed {
            step: Some(deleted.step),
            pushed: true,
            retired: false,
            kept: false,
        }));
        let undo = edits.replay(1, Replay::Undo).unwrap();
        assert_eq!(undo.step, created.step, "the refused save left no step");
        edits.finish(Ok(EditOutcome::Replayed {
            step: Some(created.step),
            pushed: true,
            retired: false,
            kept: false,
        }));
        let _ = edits.author(1, note());
        edits.reset("Board closed");
        assert!(!edits.saving());
        assert_eq!(
            edits.notice.as_deref(),
            Some("Board closed. Pending edit outcome unknown.")
        );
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
