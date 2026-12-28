//! What goes along with the tiles that a gesture moves or sizes, before the host has them there: the
//! arrows bound to them, and the groups around them.

use super::canvas_edit::Moves;
use easl_desktop::{BoardObject, Frame, Kind, Reroute, Scene, Shown, reroute};
use std::collections::{HashMap, HashSet};

/// The objects that follow a gesture, which it does not move itself.
#[derive(Clone, Default)]
pub(super) struct Followers {
    arrows: Vec<String>,
    groups: HashSet<String>,
}

impl Followers {
    /// Those of the objects that `moves`.
    pub(super) fn of(scene: &Scene, moves: impl Fn(&str) -> bool) -> Self {
        let arrows = scene.objects.iter()
            .filter(|object| object.arrow().is_some_and(|arrow| arrow.follows(&moves)))
            .map(|object| object.id.clone()).collect();
        let around: Vec<_> = scene.objects.iter().filter(|object| object.kind == Kind::Group && !moves(&object.id)).collect();
        let mut groups = HashSet::new();
        // A group follows a group in it.
        loop {
            let found: Vec<_> = around.iter().filter(|group| {
                !groups.contains(&group.id) && group.members().iter().any(|id| moves(id) || groups.contains(id))
            }).map(|group| group.id.clone()).collect();
            if found.is_empty() {
                return Self { arrows, groups };
            }
            groups.extend(found);
        }
    }

    pub(super) fn and(mut self, more: &Self) -> Self {
        for arrow in &more.arrows {
            if !self.arrows.contains(arrow) {
                self.arrows.push(arrow.clone());
            }
        }
        self.groups.extend(more.groups.iter().cloned());
        self
    }
}

/// Where an arrow goes for now.
pub(super) struct Path {
    pub(super) points: Box<[[f64; 2]]>,
    pub(super) frame: Frame,
    /// It moves as it is, with its caption.
    pub(super) whole: bool,
}

/// Where the followers of a gesture show.
#[derive(Default)]
pub(super) struct Following<'a> {
    paths: HashMap<&'a str, Path>,
    groups: HashMap<&'a str, Frame>,
}

/// The box around the points of an arrow, with room to paint a line without width.
pub(super) fn around(points: &[[f64; 2]]) -> Frame {
    let [low, high] = points.iter().fold([[f64::INFINITY; 2], [f64::NEG_INFINITY; 2]], |[low, high], point| {
        [[low[0].min(point[0]), low[1].min(point[1])], [high[0].max(point[0]), high[1].max(point[1])]]
    });
    Frame { x: low[0], y: low[1], w: (high[0] - low[0]).max(1.), h: (high[1] - low[1]).max(1.) }
}

pub(super) fn union(a: Frame, b: Frame) -> Frame {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Frame { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
}

impl<'a> Following<'a> {
    /// `find` has an object of the scene by its ID, and `row_y` where a code tile shows a line.
    pub(super) fn new(
        moves: Moves<'_>, scene: &'a Scene, find: impl Fn(&str) -> Option<&'a BoardObject>,
        mut row_y: impl FnMut(Shown<'a>, f64) -> Option<f64>,
    ) -> Self {
        let followers = moves.followers();
        let shown = |object: &'a BoardObject| Shown { object, frame: moves.shown(object, object.frame) };
        let mut following = Self::default();
        let (mut live, mut whole): (Vec<Reroute>, Vec<_>) = (Vec::new(), Vec::new());
        for id in &followers.arrows {
            let Some(arrow) = find(id) else { continue };
            match arrow.shown_between(moves.delta(id), |id| find(id).map(shown), &mut row_y) {
                Some(Ok(reroute)) => live.push(reroute),
                Some(Err(points)) => whole.push((arrow.id.as_str(), points)),
                None => {}
            }
        }
        for (id, points) in whole {
            let Some(arrow) = find(id) else { continue };
            // As its bounds on the board moved, from which its caption is placed.
            let by = arrow.arrow().and_then(|arrow| Some((points.first()?, arrow.path().first()?)))
                .map_or([0.; 2], |(now, was)| [now[0] - was[0], now[1] - was[1]]);
            let frame = arrow.drawable_frame().unwrap_or_else(|| around(&points));
            following.paths.insert(id, Path { points, frame: Frame { x: frame.x + by[0], y: frame.y + by[1], ..frame }, whole: true });
        }
        if !live.is_empty() {
            let routes = reroute(&live, scene.objects.iter().map(shown));
            for (live, points) in live.iter().zip(routes) {
                following.paths.insert(&live.object.id, Path { frame: around(&points), points, whole: false });
            }
        }
        for id in &followers.groups {
            if let Some(group) = find(id)
                && let Some(frame) = fitted(group, &followers, &find, &|object| shown(object).frame, 0)
            {
                following.groups.insert(&group.id, frame);
            }
        }
        following
    }

    /// The arrow whose end the user drags.
    pub(super) fn aimed(arrow: &Reroute<'a>, scene: &'a Scene) -> Self {
        let tiles = scene.objects.iter().map(|object| Shown { object, frame: object.frame });
        let points = reroute(std::slice::from_ref(arrow), tiles).remove(0);
        Self { paths: HashMap::from([(arrow.object.id.as_str(), Path { frame: around(&points), points, whole: false })]), ..Self::default() }
    }

    pub(super) fn path(&self, id: &str) -> Option<&Path> {
        self.paths.get(id)
    }

    pub(super) fn frame(&self, id: &str) -> Option<Frame> {
        self.groups.get(id).copied().or_else(|| Some(self.paths.get(id)?.frame))
    }

    pub(super) fn frames(&self) -> impl Iterator<Item = (&'a str, Frame)> + '_ {
        self.paths.iter().map(|(id, path)| (*id, path.frame)).chain(self.groups.iter().map(|(id, frame)| (*id, *frame)))
    }
}

/// `group` as far around its members where they are `shown` as it is around them on the board.
fn fitted<'a>(
    group: &'a BoardObject, followers: &Followers, find: &impl Fn(&str) -> Option<&'a BoardObject>,
    shown: &impl Fn(&'a BoardObject) -> Frame, depth: usize,
) -> Option<Frame> {
    // Groups nest as deep as a user nests them, and a board can hold a circle of them.
    if depth == 16 {
        return None;
    }
    let mut both: Option<[Frame; 2]> = None;
    for member in group.members().iter().filter_map(|id| find(id)).filter(|member| {
        member.kind != Kind::Arrow && !member.archived() && member.id != group.id && member.drawable_frame().is_some()
    }) {
        let now = if followers.groups.contains(&member.id) { fitted(member, followers, find, shown, depth + 1)? } else { shown(member) };
        both = Some(both.map_or([member.frame, now], |[was, is]| [union(was, member.frame), union(is, now)]));
    }
    let ([was, is], frame) = (both?, group.frame);
    let (left, top) = (was.x - frame.x, was.y - frame.y);
    Some(Frame { x: is.x - left, y: is.y - top, w: is.w + frame.w - was.w, h: is.h + frame.h - was.h })
}

#[cfg(test)]
mod tests {
    use super::super::canvas_edit::{Gesture, Handle, Selection};
    use super::*;
    use serde_json::{Value, json};

    fn scene(objects: Value) -> Scene {
        let snapshot = json!({"board": "brd_t", "root": "/t", "revision": 1, "objects": objects});
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    fn tile(id: &str, [x, y, w, h]: [f64; 4]) -> Value {
        json!({"id": id, "type": "note", "z": 1, "rev": 1, "frame": {"x": x, "y": y, "w": w, "h": h}, "props": {}})
    }

    fn arrow(id: &str, frame: [f64; 4], from: Value, to: Value, route: &str) -> Value {
        json!({"id": id, "type": "arrow", "z": 2, "rev": 1, "frame": {"x": frame[0], "y": frame[1], "w": frame[2], "h": frame[3]},
            "props": {"from": from, "to": to, "route": route}})
    }

    fn follow<'a>(scene: &'a Scene, gesture: &Gesture) -> Following<'a> {
        Following::new(gesture.preview().unwrap(), scene, |id| scene.object(id), |_, _| None)
    }

    #[test]
    fn arrows_stay_on_the_tiles_that_a_drag_moves_and_groups_around_them() {
        let bound = |id: &str| json!({"object": id});
        let board = |b: [f64; 4], ab: [f64; 4]| scene(json!([
            tile("a", [0., 0., 100., 100.]), tile("b", b), tile("c", [300., 300., 100., 100.]),
            arrow("ab", ab, bound("a"), bound("b"), "straight"),
            arrow("bc", [350., 106., 0., 188.], bound("b"), bound("c"), "avoid"),
            {"id": "g", "type": "group", "z": 0, "rev": 1, "frame": {"x": 276, "y": -56, "w": 148, "h": 480}, "props": {"members": ["b", "c"]}},
            {"id": "outer", "type": "group", "z": 0, "rev": 1, "frame": {"x": 252, "y": -112, "w": 196, "h": 560}, "props": {"members": ["g"]}},
        ]));
        let scene = board([300., 0., 100., 100.], [106., 50., 188., 0.]);
        let mut gesture = Gesture::new(&scene, scene.object("b").unwrap(), [350., 10.], 1., None);
        gesture.motion([450., 40.]);
        let following = follow(&scene, &gesture);
        // Where the board has them once the tile is there.
        let there = board([400., 30., 100., 100.], [106., 65., 288., 0.]);
        for id in ["ab", "bc"] {
            assert_eq!(&*following.path(id).unwrap().points, there.object(id).unwrap().arrow().unwrap().path(), "{id}");
        }
        assert_eq!(following.frame("g"), Some(Frame { x: 276., y: -26., w: 248., h: 450. }));
        assert_eq!(following.frame("outer"), Some(Frame { x: 252., y: -82., w: 296., h: 530. }));

        // Both ends at once carry the arrow as it is.
        let mut selection = Selection::default();
        selection.replace(["a", "b"].into_iter());
        let mut gesture = Gesture::multi(&scene, &selection, scene.object("a").unwrap(), [10., 10.], 1.);
        gesture.motion([30., 50.]);
        let following = follow(&scene, &gesture);
        assert_eq!(&*following.path("ab").unwrap().points, [[126., 90.], [314., 90.]]);

        let bottom = Handle::points(scene.object("b").unwrap().frame).find(|(_, at)| *at == [400., 100.]).unwrap().0;
        let mut gesture = Gesture::new(&scene, scene.object("b").unwrap(), [400., 100.], 1., Some(bottom));
        gesture.motion([400., 200.]);
        assert_eq!(follow(&scene, &gesture).path("bc").unwrap().points[0], [350., 206.]);
    }
}
