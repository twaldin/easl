use super::Selection;
use easl_desktop::{BoardObject, Frame, Kind, Scene};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Heading {
    Left,
    Right,
    Up,
    Down,
}

impl Heading {
    fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Up => Self::Down,
            Self::Down => Self::Up,
        }
    }
}

#[derive(Debug)]
pub(super) enum Destination<'a> {
    Tile(&'a BoardObject),
    Stop(&'a BoardObject),
    End,
}

struct Move {
    from: String,
    to: String,
    heading: Heading,
}

#[derive(Default)]
pub(super) struct Walk {
    trail: VecDeque<Move>,
}

impl Walk {
    pub(super) fn step<'a>(
        &mut self,
        scene: &'a Scene,
        selection: &Selection,
        heading: Heading,
        center: [f64; 2],
    ) -> Option<Destination<'a>> {
        if matches!(heading, Heading::Left | Heading::Right)
            && let Some(destination) = authored_step(scene, selection, heading, center)
        {
            if matches!(destination, Destination::Stop(_)) {
                self.clear();
            }
            return Some(destination);
        }

        let mut source = None;
        let mut frame = None;
        if selection.len() != 0 {
            for tile in scene
                .objects
                .iter()
                .filter(|object| selection.contains(&object.id) && is_tile(object))
            {
                source = frame.is_none().then_some(tile.id.as_str());
                frame = Some(frame.map_or(tile.frame, |frame| union(frame, tile.frame)));
            }
        }
        let from = frame.unwrap_or(Frame {
            x: center[0],
            y: center[1],
            w: 0.,
            h: 0.,
        });
        if let Some(last) = self.trail.back() {
            if source != Some(last.to.as_str()) {
                self.clear();
            } else if heading == last.heading.opposite()
                && let Some(tile) = scene
                    .objects
                    .iter()
                    .find(|tile| tile.id == last.from && is_tile(tile))
            {
                self.trail.pop_back();
                return Some(Destination::Tile(tile));
            }
        }
        let target = scene
            .objects
            .iter()
            .filter(|object| is_tile(object) && !selection.contains(&object.id))
            .filter_map(|tile| Some((tile, neighbor_rank(from, tile.frame, heading)?)))
            .min_by(|(a, rank_a), (b, rank_b)| compare(rank_a, rank_b).then_with(|| a.id.cmp(&b.id)))?
            .0;
        if let Some(source) = source {
            const LIMIT: usize = 64;
            if self.trail.len() == LIMIT {
                self.trail.pop_front();
            }
            self.trail.push_back(Move {
                from: source.to_owned(),
                to: target.id.clone(),
                heading,
            });
        }
        Some(Destination::Tile(target))
    }

    pub(super) fn clear(&mut self) {
        self.trail.clear();
    }
}

fn is_tile(object: &BoardObject) -> bool {
    !matches!(
        object.kind,
        Kind::Shape | Kind::Arrow | Kind::Group | Kind::Unknown(_)
    )
}

fn authored_step<'a>(
    scene: &'a Scene,
    selection: &Selection,
    heading: Heading,
    center: [f64; 2],
) -> Option<Destination<'a>> {
    let source = match selection.single() {
        Some(id) => Some(scene.objects.iter().find(|object| object.id == id)?),
        None if selection.len() == 0 && heading == Heading::Right => None,
        _ => return None,
    };
    let can_start =
        heading == Heading::Right && source.is_none_or(|source| source.kind == Kind::Group);
    let mut raw_links = scene
        .objects
        .iter()
        .filter_map(|object| object.arrow()?.step_ends())
        .filter(|&(from, to)| {
            can_start || source.is_some_and(|source| source.id == from || source.id == to)
        })
        .peekable();
    raw_links.peek()?;
    let visible: HashMap<_, _> = scene
        .objects
        .iter()
        .filter(|object| !matches!(object.kind, Kind::Unknown(_)))
        .map(|object| (object.id.as_str(), object))
        .collect();
    let links = raw_links.filter_map(|(from, to)| Some((*visible.get(from)?, *visible.get(to)?)));

    if let Some(source) = source {
        let mut is_stop = false;
        let next = links
            .clone()
            .filter_map(|(from, to)| {
                let (from, to) = if heading == Heading::Right {
                    (from, to)
                } else {
                    (to, from)
                };
                is_stop |= to.id == source.id;
                (from.id == source.id).then_some(to)
            })
            .min_by(|a, b| reading_order(a, b));
        if let Some(stop) = next {
            return Some(Destination::Stop(stop));
        }
        if is_stop {
            return Some(Destination::End);
        }
    }
    if !can_start {
        return None;
    }
    let members = source.map(|group| group_members(scene, group));
    start(links, members.as_ref(), center).map(Destination::Stop)
}

fn group_members<'a>(scene: &'a Scene, root: &'a BoardObject) -> HashSet<&'a str> {
    let groups: HashMap<_, _> = scene
        .on_board()
        .filter(|object| !object.members().is_empty())
        .map(|group| (group.id.as_str(), group))
        .collect();
    let mut members = HashSet::from([root.id.as_str()]);
    let mut pending = vec![root];
    while let Some(group) = pending.pop() {
        for member in group.members() {
            if members.insert(member.as_str())
                && let Some(&nested) = groups.get(member.as_str())
            {
                pending.push(nested);
            }
        }
    }
    members.remove(root.id.as_str());
    members
}

struct Node<'a> {
    stop: &'a BoardObject,
    adjacent: Vec<&'a str>,
    has_incoming: bool,
}

impl<'a> Node<'a> {
    fn new(stop: &'a BoardObject) -> Self {
        Self {
            stop,
            adjacent: Vec::new(),
            has_incoming: false,
        }
    }
}

fn start<'a>(
    links: impl Iterator<Item = (&'a BoardObject, &'a BoardObject)>,
    members: Option<&HashSet<&str>>,
    center: [f64; 2],
) -> Option<&'a BoardObject> {
    let mut graph = HashMap::new();
    let in_scope =
        |stop: &BoardObject| members.is_none_or(|members| members.contains(stop.id.as_str()));
    for (from, to) in links {
        let (from_in, to_in) = (in_scope(from), in_scope(to));
        if from_in {
            let node = graph
                .entry(from.id.as_str())
                .or_insert_with(|| Node::new(from));
            if to_in {
                node.adjacent.push(to.id.as_str());
            }
        }
        if to_in {
            let node = graph
                .entry(to.id.as_str())
                .or_insert_with(|| Node::new(to));
            if from_in {
                node.adjacent.push(from.id.as_str());
                node.has_incoming = true;
            }
        }
    }

    let mut seen = HashSet::new();
    let mut pending = Vec::new();
    let mut nearest = None::<(&BoardObject, f64)>;
    for (&id, seed) in &graph {
        if !seen.insert(id) {
            continue;
        }
        let mut entry = seed;
        let mut bounds = seed.stop.frame;
        pending.push(seed);
        while let Some(node) = pending.pop() {
            bounds = union(bounds, node.stop.frame);
            // Only a component without a root falls back to its first stop in reading order.
            if node
                .has_incoming
                .cmp(&entry.has_incoming)
                .then_with(|| reading_order(node.stop, entry.stop))
                == Ordering::Less
            {
                entry = node;
            }
            for &id in &node.adjacent {
                if seen.insert(id) {
                    pending.push(&graph[id]);
                }
            }
        }
        let [x, y] = center;
        let dx = (bounds.x - x).max(x - (bounds.x + bounds.w)).max(0.);
        let dy = (bounds.y - y).max(y - (bounds.y + bounds.h)).max(0.);
        let distance = dx * dx + dy * dy;
        if nearest.is_none_or(|(stop, best)| {
            distance
                .total_cmp(&best)
                .then_with(|| reading_order(entry.stop, stop))
                == Ordering::Less
        }) {
            nearest = Some((entry.stop, distance));
        }
    }
    nearest.map(|(stop, _)| stop)
}

fn reading_order(a: &BoardObject, b: &BoardObject) -> Ordering {
    a.frame.y.total_cmp(&b.frame.y)
        .then(a.frame.x.total_cmp(&b.frame.x))
        .then_with(|| a.id.cmp(&b.id))
}

pub(super) fn union(a: Frame, b: Frame) -> Frame {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    Frame {
        x,
        y,
        w: (a.x + a.w).max(b.x + b.w) - x,
        h: (a.y + a.h).max(b.y + b.h) - y,
    }
}

type Rank = (bool, f64, f64);

fn compare((off_a, gap_a, distance_a): &Rank, (off_b, gap_b, distance_b): &Rank) -> Ordering {
    off_a.cmp(off_b).then(gap_a.total_cmp(gap_b)).then(distance_a.total_cmp(distance_b))
}

/// The tile that the selection goes to when those in `from` close: the best neighbor in any
/// direction, or else the closest of those that no direction reaches. Only among `members`, if any.
pub(super) fn nearest<'a>(scene: &'a Scene, members: Option<&[String]>, from: Frame) -> Option<&'a BoardObject> {
    let tiles = || scene.objects.iter().filter(|object| {
        is_tile(object) && !object.archived() && members.is_none_or(|members| members.contains(&object.id))
    });
    tiles()
        .filter_map(|tile| {
            let ranks = [Heading::Left, Heading::Right, Heading::Up, Heading::Down].into_iter()
                .filter_map(|heading| neighbor_rank(from, tile.frame, heading));
            Some((tile, ranks.min_by(compare)?))
        })
        .min_by(|(a, rank_a), (b, rank_b)| compare(rank_a, rank_b).then_with(|| a.id.cmp(&b.id)))
        .map(|(tile, _)| tile)
        .or_else(|| {
            let far = |tile: &BoardObject| {
                let ([x, y], [at_x, at_y]) = (super::center(tile.frame), super::center(from));
                (x - at_x).hypot(y - at_y)
            };
            tiles().min_by(|a, b| far(a).total_cmp(&far(b)))
        })
}

fn neighbor_rank(from: Frame, to: Frame, heading: Heading) -> Option<Rank> {
    let spans = |frame: Frame| match heading {
        Heading::Left | Heading::Right => (frame.x, frame.w, frame.y, frame.h),
        Heading::Up | Heading::Down => (frame.y, frame.h, frame.x, frame.w),
    };
    let (a, aw, p, pw) = spans(from);
    let (b, bw, q, qw) = spans(to);
    let along_center = (b + bw / 2.) - (a + aw / 2.);
    let along = match heading {
        Heading::Right | Heading::Down if along_center > 0. && b > a => b - (a + aw),
        Heading::Left | Heading::Up if along_center < 0. && b + bw < a + aw => a - (b + bw),
        _ => return None,
    }
    .max(0.);
    let overlap = (p + pw).min(q + qw) - p.max(q);
    let in_line = overlap > 0. && overlap >= pw.min(qw) / 4.;
    let across_center = (q + qw / 2.) - (p + pw / 2.);
    let gap = if in_line {
        along
    } else {
        along + 2. * (q - (p + pw)).max(p - (q + qw)).max(0.)
    };
    Some((
        !in_line,
        gap,
        along_center * along_center + across_center * across_center,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Heading::{Down, Left, Right, Up};
    use serde_json::{Value, json};

    fn object(id: &str, kind: &str, [x, y, w, h]: [f64; 4], props: Value) -> Value {
        json!({"id":id,"type":kind,"frame":{"x":x,"y":y,"w":w,"h":h},"z":0,"rev":1,"props":props})
    }

    fn tile(id: &str, x: f64, y: f64) -> Value {
        object(id, "note", [x, y, 100., 100.], json!({}))
    }

    fn group(id: &str, members: &[&str]) -> Value {
        object(id, "group", [0., 0., 500., 500.], json!({"members":members}))
    }

    fn arrow(id: &str, from: Value, to: Value, relation: &str, label: &str) -> Value {
        object(id, "arrow", [0., 0., 500., 500.], json!({
            "from":from,"to":to,"relation":relation,"label":label
        }))
    }

    fn link(from: &str, to: &str) -> Value {
        arrow(&format!("{from}-{to}"), json!({"object":from}), json!({"object":to}), "next_step", "Continue")
    }

    fn scene(objects: impl IntoIterator<Item = Value>) -> Scene {
        let objects: Vec<_> = objects.into_iter().collect();
        let snapshot = json!({"board":"brd_walk","root":"/walk","revision":1,"objects":objects});
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    fn picked(destination: Option<Destination<'_>>) -> Option<(&str, &str)> {
        match destination? {
            Destination::Stop(object) => Some(("stop", &object.id)),
            Destination::Tile(object) => Some(("tile", &object.id)),
            Destination::End => Some(("end", "")),
        }
    }

    #[test]
    fn authored_branches_choose_reading_order_in_both_directions_and_stop_at_ends() {
        let scene = scene([
            object("start", "shape", [500., 300., 100., 100.], json!({"kind":"rect"})),
            tile("a", 200., 200.), tile("b", 200., 200.), tile("right", 400., 200.),
            tile("0-lower", 0., 400.), tile("other-start", 0., 450.),
            tile("loose-left", 0., 300.), tile("loose-right", 1000., 200.),
            link("start", "0-lower"), link("start", "right"), link("start", "b"),
            link("start", "a"), link("other-start", "a"),
        ]);
        let mut walk = Walk::default();
        let mut selection = Selection::default();
        selection.select("start");
        assert_eq!(picked(walk.step(&scene, &selection, Right, [0.; 2])), Some(("stop", "a")));
        assert!(matches!(walk.step(&scene, &selection, Left, [900., 350.]), Some(Destination::End)));
        selection.select("a");
        assert_eq!(picked(walk.step(&scene, &selection, Left, [0.; 2])), Some(("stop", "start")));
        assert!(matches!(walk.step(&scene, &selection, Right, [0.; 2]), Some(Destination::End)));
    }

    #[test]
    fn only_exact_drawable_object_links_count_and_an_arrow_can_be_a_stop() {
        let scene = scene([
            tile("source", 0., 0.), tile("plain", 150., 0.),
            object("hidden", "question", [200., 0., 100., 100.], json!({"archived":true})),
            object("empty", "note", [300., 0., 0., 0.], json!({})),
            arrow("caption", json!({"object":"source"}), json!({"object":"plain"}), "calls", "next_step"),
            arrow("other-case", json!({"object":"source"}), json!({"object":"plain"}), "Next_step", ""),
            arrow("free", json!({"object":"source"}), json!({"point":[500,50]}), "next_step", ""),
            arrow("bad", json!({"object":"source"}), json!({"object":7}), "next_step", ""),
            link("source", "missing"), link("source", "hidden"), link("source", "empty"),
            link("source", "source"), link("plain", "caption"),
        ]);
        let mut walk = Walk::default();
        let mut selection = Selection::default();
        selection.select("source");
        assert_eq!(picked(walk.step(&scene, &selection, Right, [0.; 2])), Some(("tile", "plain")));
        selection.select("plain");
        assert_eq!(picked(walk.step(&scene, &selection, Right, [0.; 2])), Some(("stop", "caption")));
        selection.select("caption");
        assert_eq!(picked(walk.step(&scene, &selection, Left, [0.; 2])), Some(("stop", "plain")));
    }

    #[test]
    fn a_nested_group_starts_at_its_root_even_when_a_later_stop_reads_first() {
        let scene = scene([
            tile("last", 400., 0.), tile("first", 1500., 600.), tile("middle", 800., 300.),
            tile("near", 0., 0.), tile("near-end", 150., 0.),
            group("outer", &["inner", "last"]), group("inner", &["first", "middle"]),
            link("first", "middle"), link("middle", "last"), link("near", "near-end"),
        ]);
        let mut selection = Selection::default();
        selection.select("outer");
        let mut walk = Walk::default();
        assert_eq!(picked(walk.step(&scene, &selection, Right, [0.; 2])), Some(("stop", "first")));
        selection.clear();
        assert_eq!(picked(walk.step(&scene, &selection, Right, [0.; 2])), Some(("stop", "near")));
    }

    #[test]
    fn a_loop_starts_at_its_reading_order_first_stop_if_its_component_bounds_are_nearest() {
        let scene = scene([
            tile("right", 900., 0.), tile("left", 0., 400.),
            tile("closer-entry", 400., 600.), tile("closer-exit", 600., 600.),
            link("right", "left"), link("left", "right"), link("closer-entry", "closer-exit"),
        ]);
        let mut walk = Walk::default();
        assert_eq!(picked(walk.step(&scene, &Selection::default(), Right, [550., 450.])), Some(("stop", "right")));
    }

    #[test]
    fn geometry_prefers_aligned_visible_tiles_beyond_the_near_edge() {
        let scene = scene([
            tile("source", 0., 0.), tile("diagonal", 90., 110.), tile("in-line", 75., 300.),
            object("overlaps-near-edge", "note", [0., 0., 100., 400.], json!({})),
            object("shape", "shape", [0., 150., 100., 100.], json!({"kind":"rect"})),
            object("hidden", "question", [0., 160., 100., 100.], json!({"archived":true})),
            object("unsupported", "future", [0., 170., 100., 100.], json!({})),
            group("group", &["source"]), link("source", "diagonal"),
        ]);
        let mut walk = Walk::default();
        let mut selection = Selection::default();
        selection.select("source");
        assert_eq!(picked(walk.step(&scene, &selection, Down, [0.; 2])), Some(("tile", "in-line")));
        selection.select("shape");
        assert_eq!(picked(walk.step(&scene, &selection, Up, [100., 295.])), Some(("tile", "diagonal")));
    }

    #[test]
    fn a_geometric_run_unwinds_even_when_another_tile_is_a_closer_reverse_neighbor() {
        let scene = scene([
            tile("a", 0., 0.), tile("b", 100., 110.), tile("c", 50., 200.), tile("d", 50., 400.),
        ]);
        let mut walk = Walk::default();
        let mut selection = Selection::default();
        for (from, heading, to) in [("a", Down, "c"), ("c", Down, "d"), ("d", Up, "c"), ("c", Up, "a")] {
            selection.select(from);
            assert_eq!(picked(walk.step(&scene, &selection, heading, [0.; 2])), Some(("tile", to)));
        }
        selection.select("a");
        assert_eq!(picked(walk.step(&scene, &selection, Down, [0.; 2])), Some(("tile", "c")));
        walk.clear();
        selection.select("c");
        assert_eq!(picked(walk.step(&scene, &selection, Up, [0.; 2])), Some(("tile", "b")));
    }

    #[test]
    fn the_nearest_tile_takes_the_place_of_closed_ones() {
        let scene = scene([
            tile("far", 900., 0.), tile("right", 150., 0.), tile("below", 0., 400.), tile("askew", 160., 160.),
            object("group", "group", [-20., -20., 400., 600.], json!({"members": ["below", "askew"]})),
        ]);
        let from = Frame { x: 0., y: 0., w: 100., h: 100. };
        let near = |members: Option<&[String]>, from| nearest(&scene, members, from).map(|tile| &*tile.id);
        assert_eq!(near(None, from), Some("right"));
        let members = scene.object("group").unwrap().members();
        assert_eq!(near(Some(members), from), Some("below"), "it stays in the entered group");
        assert_eq!(near(Some(&[]), from), None);
        // It was on top of the only one left, which no direction reaches.
        assert_eq!(near(Some(&members[1..]), Frame { x: 170., y: 170., w: 60., h: 60. }), Some("askew"));
    }

    #[test]
    fn multiple_selected_tiles_use_their_combined_frame_not_the_view_center() {
        let scene = scene([
            tile("upper", 0., 0.),
            tile("lower", 500., 300.),
            tile("above-gap", -150., 0.),
            tile("below-gap", 300., 300.),
            tile("gap", 175., 150.),
            link("lower", "below-gap"),
        ]);
        let mut selection = Selection::default();
        selection.select("upper");
        selection.toggle("lower");
        assert_eq!(
            picked(Walk::default().step(&scene, &selection, Left, [500., 350.])),
            Some(("tile", "gap"))
        );
    }
}
