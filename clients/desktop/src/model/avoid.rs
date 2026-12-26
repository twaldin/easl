//! The ports and route the host searches for an `avoid` arrow: `Router` and `planner` in
//! easld/internal/route. The host routes a board's `avoid` arrows together. It picks each arrow's
//! sides by searching an orthogonal grid around the tiles in its way from every side of its tail
//! to every side of its head, spreads the arrows that end on the same side along it, and searches
//! again between those ports. This module does the same for each arrow alone: it picks the sides
//! and ports the host picks, and between them it draws the route that a lone arrow takes. The host
//! also keeps arrows apart where they cross or run together, which the wire does not say but for
//! each route's bounds. So each route moves inside its own, and where it would run through a tile
//! there, or its ends lie outside them, it is searched for again inside them.

use super::{
    ARROW_GAP, Frame, PARALLEL_SPACING, Target, boundary, clamp, overlap_middle, simplified,
};
use std::{
    cmp::Ordering,
    collections::{BTreeSet, HashMap},
    sync::{Mutex, PoisonError},
};

/// `AvoidMargin`: the clearance an `avoid` route keeps from the tiles it passes. A search starts
/// and ends this far off an outline.
const MARGIN: f64 = 18.;
/// `minStub`: how short the host's moving routes apart leaves a route's first and last legs, from
/// its ports.
const MIN_STUB: f64 = 10.;
/// What a turn costs, in points of length.
const BEND: f64 = 60.;
/// What leaving or entering by a side costs: one that faces the other end against the flow, one
/// across the wider gap when the ends are not in flow order, one that faces neither way, and one
/// that faces away.
const OFF_FLOW: f64 = 150.;
const OFF_AXIS: f64 = 20.;
const SIDE_EXIT: f64 = 100.;
const U_TURN: f64 = 240.;
/// What entering a tile it may cross costs a search inside a route's bounds that crosses as few
/// of them as it can: more than all else a route there costs.
const CROSSING: f64 = 1e9;
/// What running along a tile's margin, a group's border, or across its title band adds to each
/// point of length, as the host's `float32` adds it.
const HUG: f32 = 0.3;
const BORDER: f32 = 1.5;
const TITLED: f32 = 2.;
const BORDER_BAND: f64 = 6.;
/// How far outside a group a route may run along it.
const REGION_CLEARANCE: f64 = 12.;
/// How far past its ends a search looks before it looks at the whole board.
const REACH: f64 = 480.;
/// `GroupTitleHeight`.
const TITLE_HEIGHT: f64 = 32.;
const EPSILON: f64 = 0.001;
/// The most grid nodes the host searches: a board with more routes every `avoid` arrow
/// orthogonally.
const MOST_NODES: usize = 1_000_000;
/// How many boards' routes are kept: those of the tabs a user switches between.
const KEPT: usize = 8;

/// Outward from an outline: right, down, left, or up.
type Heading = usize;

/// Each arrow's route, `None` for one routed orthogonally: see `routes`.
type Routes = Vec<Option<Box<[[f64; 2]]>>>;

/// The routes last found, the newest last, each by all that its search read. Every snapshot of a
/// board is routed, and most change no tile's frame and no arrow.
pub(super) type Found = Mutex<Vec<(String, Routes)>>;

#[cfg(test)]
thread_local! {
    pub(super) static SEARCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// An `avoid` arrow: its ends, the objects they bind, `None` for a free point, and its bounds on
/// the wire, those of the host's route.
#[derive(Debug)]
pub(super) struct Avoid<'a> {
    pub id: &'a str,
    pub ends: [Target; 2],
    pub objects: [Option<&'a str>; 2],
    pub frame: Frame,
    /// The user moves its ends, so the host has yet to route it and `frame` says nothing.
    pub live: bool,
}

/// An arrow with both ends placed, of any route, from which the board's flow follows.
#[derive(Debug)]
pub(super) struct Link<'a> {
    pub objects: [Option<&'a str>; 2],
    pub aims: [Frame; 2],
}

/// What a route goes around: a tile, text, or a filled shape.
#[derive(Debug)]
pub(super) struct Obstacle<'a> {
    pub id: &'a str,
    pub rect: Frame,
}

/// A group: routes keep off its border and title, and follow its flow.
#[derive(Debug)]
pub(super) struct Region<'a> {
    pub id: &'a str,
    pub frame: Frame,
    /// Its members, nested groups expanded, in an order of their own, so that the same group
    /// prints the same: see `Found`.
    pub members: BTreeSet<&'a str>,
    pub flow: Option<Heading>,
}

/// Where a route leaves or enters an end: on its outline, `ARROW_GAP` off it, with the stub
/// `MARGIN` off it where the grid search starts or ends.
#[derive(Clone, Copy, Debug)]
struct Port {
    point: [f64; 2],
    stub: [f64; 2],
    heading: Heading,
    /// What a route that uses it pays: a side against the flow costs more.
    cost: f64,
}

impl Port {
    /// Where the host can turn a route that uses it, once it has moved routes apart: `MIN_STUB`
    /// out from its point, or the point itself for a free end, which has no leg.
    fn early(&self) -> [f64; 2] {
        if self.stub == self.point {
            return self.point;
        }
        let [dx, dy] = [[1., 0.], [0., 1.], [-1., 0.], [0., -1.]][self.heading];
        [self.point[0] + dx * MIN_STUB, self.point[1] + dy * MIN_STUB]
    }
}

/// One arrow, ready to route.
struct Item<'a> {
    arrow: &'a Avoid<'a>,
    /// The ports each end has, one a side.
    candidates: [Vec<Port>; 2],
    /// End boxes, grown by `MARGIN`, that it keeps out of though nothing else does: an unfilled
    /// shape's.
    extra: Vec<Frame>,
}

/// A route the search found, between the ports it chose: each point it passes, from port to
/// port, where it turns back on itself too, which the host's route, `simplified`, leaves out.
struct Chosen {
    ports: [Port; 2],
    path: Vec<[f64; 2]>,
}

fn grown(rect: Frame, by: f64) -> Frame {
    Frame {
        x: rect.x - by,
        y: rect.y - by,
        w: rect.w + by * 2.,
        h: rect.h + by * 2.,
    }
}

fn manhattan(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).abs() + (a[1] - b[1]).abs()
}

/// The box of the object an end binds, or `None` for a free point.
fn own_box(end: Target) -> Option<Frame> {
    match end {
        Target::Point(_) => None,
        Target::Outline { rect, .. } | Target::Row { rect, .. } => Some(rect),
    }
}

/// Each arrow's route, from its tail to its head, in the order given: `None` for one the host
/// routes orthogonally between its facing sides, as it does when no search finds a way or the
/// board is too big to search. `regions` gives the board's groups, which only a board small
/// enough to search needs. A search that `known` has is not made again.
pub(super) fn routes<'a>(
    known: &Found,
    arrows: &[Avoid],
    links: &[Link],
    obstacles: &[Obstacle],
    regions: impl FnOnce() -> Vec<Region<'a>>,
) -> Routes {
    // Every grid has a line at each edge of every obstacle grown by `MARGIN`, and more. A board
    // whose edges alone make more nodes than the host searches is routed orthogonally before its
    // groups' members are gathered, and before any work that grows with the square of its
    // obstacles or its arrows.
    let (mut xs, mut ys) = (
        Vec::with_capacity(obstacles.len() * 2),
        Vec::with_capacity(obstacles.len() * 2),
    );
    for obstacle in obstacles {
        let rect = grown(obstacle.rect, MARGIN);
        xs.extend([rect.x, rect.x + rect.w]);
        ys.extend([rect.y, rect.y + rect.h]);
    }
    if grid_lines(xs.clone()).len() * grid_lines(ys.clone()).len() > MOST_NODES {
        return vec![None; arrows.len()];
    }
    let regions = regions();
    // A number prints as the shortest text that reads back as it, so equal text is equal input.
    let key = format!("{arrows:?}{links:?}{obstacles:?}{regions:?}");
    let known = || known.lock().unwrap_or_else(PoisonError::into_inner);
    {
        let mut known = known();
        if let Some(at) = known.iter().position(|(of, _)| *of == key) {
            known[at..].rotate_left(1);
            return known.last().unwrap().1.clone();
        }
    }
    // Not under the lock: another board's snapshot need not wait for this search.
    let found = search(arrows, links, obstacles, &regions, xs, ys);
    let mut known = known();
    if known.len() == KEPT {
        known.remove(0);
    }
    known.push((key, found.clone()));
    found
}

/// `routes`, on a board small enough to search, with the edges of its grown obstacles.
fn search(
    arrows: &[Avoid],
    links: &[Link],
    obstacles: &[Obstacle],
    regions: &[Region],
    xs: Vec<f64>,
    ys: Vec<f64>,
) -> Routes {
    let mut found = vec![None; arrows.len()];
    // The host routes them in the order of their IDs.
    let mut order: Vec<usize> = (0..arrows.len()).collect();
    order.sort_by_key(|&index| arrows[index].id);
    let flows = flows(arrows, links, regions);
    let items: Vec<Item> = order
        .iter()
        .map(|&index| prepare(&arrows[index], flows[index], obstacles))
        .collect();
    let (base_xs, base_ys) = base_lines(xs, ys, &items, obstacles, regions);
    let lines = |points: &mut dyn Iterator<Item = [f64; 2]>| {
        let (mut xs, mut ys) = (base_xs.clone(), base_ys.clone());
        for [x, y] in points {
            xs.push(x);
            ys.push(y);
        }
        let (xs, ys) = (grid_lines(xs), grid_lines(ys));
        (!xs.is_empty() && !ys.is_empty() && xs.len() * ys.len() <= MOST_NODES).then_some((xs, ys))
    };
    let ends = |port: &Port| [port.stub, port.point];
    let candidates = || {
        items
            .iter()
            .flat_map(|item| item.candidates.iter().flatten())
    };
    // Pass 1: every side of both ends, each arrow alone.
    let Some(first) = lines(&mut candidates().flat_map(ends)) else {
        return found;
    };
    let mut scratch = Scratch::default();
    let grid = Grid::new(&first.0, &first.1, obstacles, regions);
    let chosen: Vec<Option<Chosen>> = items
        .iter()
        .map(|item| {
            let [starts, goals] = &item.candidates;
            grid.search(&mut scratch, item, obstacles, starts, goals)
        })
        .collect();
    // Ports: arrows that share a side spread along it. Then, as on the host, every arrow searches
    // again between its ports, else from every side, on a grid with their lines: the first grid
    // where no port moved, as a search from one port can find another route of the same cost.
    // One that finds no way keeps its first route, as all do where that grid would be too big.
    let assigned = assign_ports(&items, &chosen);
    let ported = || assigned.iter().flatten().flatten().chain(candidates());
    let again = lines(&mut ported().flat_map(ends));
    let grid = match &again {
        Some(lines) if *lines == first => Some(grid),
        Some((xs, ys)) => {
            drop(grid);
            Some(Grid::new(xs, ys, obstacles, regions))
        }
        None => None,
    };
    let paths: Vec<Option<Chosen>> = items
        .iter()
        .zip(chosen)
        .enumerate()
        .map(|(index, (item, chosen))| {
            let chosen = chosen?;
            let (Some(grid), Some([start, goal])) = (&grid, assigned[index]) else {
                return Some(chosen);
            };
            let [starts, goals] = &item.candidates;
            let rerouted = grid
                .search(&mut scratch, item, obstacles, &[start], &[goal])
                .or_else(|| grid.search(&mut scratch, item, obstacles, starts, goals));
            Some(rerouted.unwrap_or(chosen))
        })
        .collect();
    // The host moves its routes apart, and routes arrows around each other, so its route can pass
    // a tile on the other side than this search's, leave by another side, or turn before its stub.
    // The host's route reaches each side of its bounds, the box round it, so a route moved inside
    // them that reaches each of their sides and runs through no tile stands for the host's. Any
    // other searches again inside them, a few times: out of every tile and its margin, else out
    // of every tile, as the host's tracks keep only 10 px off them; between its own ports first,
    // where they lie in the bounds, then between any there that the host's route could have; and
    // last through the tiles it may cross, which only the host's route ever runs through, as few
    // of them as it can but those that hold its ports. Each leaves and enters only by ports whose
    // legs, from the port to where the search starts or ends, run through no tile it keeps out
    // of, and then, if none of those finds a route through no tile, by any. Of the routes these
    // find, the one through the fewest tiles it may not cross, then the fewest it may, then that
    // leaves the fewest sides of the bounds unreached, is drawn, and the searches stop at one
    // through none that reaches them all. A board can have a route inside the bounds through
    // fewer that no search here finds. Only where none fits them does the route stay as found.
    let mut pending = Vec::new();
    for (index, chosen) in paths.into_iter().enumerate() {
        let Some(chosen) = chosen else {
            continue;
        };
        let arrow = items[index].arrow;
        if arrow.live {
            found[order[index]] = Some(simplified(chosen.path).into());
            continue;
        }
        match moved(arrow.frame, &chosen.path) {
            Some(moved)
                if crossings(arrow, &moved, chosen.ports, &chosen.ports, obstacles) == (0, 0)
                    && unreached(arrow.frame, &moved) == 0 =>
            {
                found[order[index]] = Some(simplified(moved).into());
            }
            moved => pending.push((index, chosen, moved)),
        }
    }
    if pending.is_empty() {
        return found;
    }
    let ports: Vec<[Vec<Port>; 2]> = pending
        .iter()
        .map(|&(index, ..)| bounded_ports(&items[index], assigned[index]))
        .collect();
    let bounds = pending.iter().flat_map(|&(index, ..)| {
        let frame = items[index].arrow.frame;
        [[frame.x, frame.y], [frame.x + frame.w, frame.y + frame.h]]
    });
    // With the lines where a route can turn before a stub it cannot use, see `Keep::early`.
    let inside = lines(
        &mut ported()
            .chain(ports.iter().flatten().flatten())
            .flat_map(|port| [port.stub, port.point, port.early()])
            .chain(bounds),
    );
    let grid = match (&inside, grid) {
        (Some(lines), grid) if Some(lines) == again.as_ref() => grid,
        (Some((xs, ys)), grid) => {
            drop(grid);
            Some(Grid::new(xs, ys, obstacles, regions))
        }
        (None, grid) => grid,
    };
    for ((index, chosen, moved), bounded) in pending.into_iter().zip(ports) {
        let item = &items[index];
        // A route through other ports is not excused the tiles that hold them, nor through one
        // outside the bounds, which the host's route does not have.
        let excused: Vec<Port> = (chosen.ports.iter().copied())
            .filter(|port| within(item.arrow.frame, port.point))
            .collect();
        let count = |route: &[[f64; 2]], ports| {
            let (others, crossable) = crossings(item.arrow, route, ports, &excused, obstacles);
            (others, crossable, unreached(item.arrow.frame, route))
        };
        let own = moved.is_some().then(|| chosen.ports.map(|port| vec![port]));
        let mut best = moved.map(|moved| (count(&moved, chosen.ports), moved));
        if let Some(grid) = &grid {
            let exempt = exemptions(item.arrow, obstacles);
            // The tiles by the bounds, those of them its search may not cross, and those it may
            // but that hold none of its ports, which it crosses as few of as it can.
            let bounds = grown(item.arrow.frame, MARGIN);
            let (mut around, mut others, mut crossable) = (Vec::new(), Vec::new(), Vec::new());
            for obstacle in obstacles {
                let rect = obstacle.rect;
                if rect.x < bounds.x + bounds.w
                    && bounds.x < rect.x + rect.w
                    && rect.y < bounds.y + bounds.h
                    && bounds.y < rect.y + rect.h
                {
                    around.push(rect);
                    if !may_cross(item.arrow, obstacle) {
                        others.push(rect);
                    } else if !holds_port(&rect, &excused) {
                        crossable.push(rect);
                    }
                }
            }
            let grown_all = |rects: &[Frame]| -> Vec<Frame> {
                rects.iter().map(|&rect| grown(rect, MARGIN)).collect()
            };
            let (exempt_margins, around_margins) = (grown_all(&exempt), grown_all(&around));
            // Each search's ports, the tiles in whose margins it may run, the tiles it keeps out
            // of, those its ports' legs keep out of, and those it pays `CROSSING` to enter: out of
            // every tile first, its own ports before any others, then through the tiles it may
            // cross, as few of them as it can, so that one it must cross, as the tile that holds
            // its port, lets it cross no other it can keep out of. A route that leaves or enters
            // a port whose leg runs through a tile crosses it, so those ports wait until the
            // searches without them find no route through no tile.
            let mut attempts = Vec::new();
            for (strict, keeps, legs, crossing) in [
                (
                    true,
                    [
                        (&exempt_margins[..], &exempt[..]),
                        (&around_margins[..], &around[..]),
                    ],
                    &around[..],
                    &[][..],
                ),
                (
                    false,
                    [
                        (&exempt_margins[..], &[][..]),
                        (&around_margins[..], &others[..]),
                    ],
                    &others[..],
                    &crossable[..],
                ),
            ] {
                for ports in own.iter().chain([&bounded]) {
                    for (margins, walls) in keeps {
                        // One that may cross none of the tiles it runs by is one made before.
                        if strict || walls.len() < margins.len() {
                            let keep = Keep {
                                exempt: margins,
                                extra: &item.extra,
                                walls,
                                legs,
                                crossing,
                                early: true,
                            };
                            attempts.push((ports, keep));
                        }
                    }
                }
            }
            // Where no leg ran through a tile, the search without them is the one made before.
            let unchecked = attempts
                .iter()
                .filter(|(ports, keep)| {
                    ports.iter().flatten().any(|port| {
                        [port.stub, port.early()].into_iter().any(|stub| {
                            keep.legs.iter().any(|&rect| through(port.point, stub, rect))
                        })
                    })
                })
                .map(|&(ports, keep)| (ports, Keep { legs: &[], ..keep }));
            for ([starts, goals], keep) in attempts.iter().copied().chain(unchecked) {
                if best.as_ref().is_some_and(|(least, _)| *least == (0, 0, 0)) {
                    break;
                }
                let Some(inside) = grid.search_inside(&mut scratch, item, keep, starts, goals)
                else {
                    continue;
                };
                let crossed = count(&inside.path, inside.ports);
                if best.as_ref().is_none_or(|(least, _)| crossed < *least) {
                    best = Some((crossed, inside.path));
                }
            }
        }
        let route = best.map_or(chosen.path, |(_, route)| route);
        found[order[index]] = Some(simplified(route).into());
    }
    found
}

/// How many sides of `bounds` the corners of `path` reach none of, give or take 0.01.
fn unreached(bounds: Frame, path: &[[f64; 2]]) -> usize {
    let sides = [
        (0, bounds.x),
        (1, bounds.y),
        (0, bounds.x + bounds.w),
        (1, bounds.y + bounds.h),
    ];
    (sides.into_iter())
        .filter(|&(axis, at)| !path.iter().any(|point| (point[axis] - at).abs() <= 0.01))
        .count()
}

/// Whether `point` lies in `bounds`, give or take 0.01.
fn within(bounds: Frame, [x, y]: [f64; 2]) -> bool {
    x >= bounds.x - 0.01
        && x <= bounds.x + bounds.w + 0.01
        && y >= bounds.y - 0.01
        && y <= bounds.y + bounds.h + 0.01
}

/// `path` with every point moved inside `bounds`, which the host's route spans, if its ends lie
/// in them: else its ports are not the host's.
fn moved(bounds: Frame, path: &[[f64; 2]]) -> Option<Vec<[f64; 2]>> {
    let ends = [*path.first()?, *path.last()?];
    let (right, bottom) = (bounds.x + bounds.w, bounds.y + bounds.h);
    ends.into_iter().all(|end| within(bounds, end)).then(|| {
        path.iter()
            .map(|&[x, y]| [x.max(bounds.x).min(right), y.max(bounds.y).min(bottom)])
            .collect()
    })
}

/// Whether `rect` holds one of `ports` or the point `MIN_STUB` off it (see `Port::early`), which
/// every route through that port runs through.
fn holds_port(rect: &Frame, ports: &[Port]) -> bool {
    ports.iter().any(|port| {
        [port.point, port.early()]
            .into_iter()
            .any(|[x, y]| Grid::inside(rect, x, y))
    })
}

/// How many obstacles `path`, from and to `ports`, runs through the inside of: those its search
/// may not cross (see `may_cross`), then those it may. It may run through the object an end binds
/// on that end's leg between its port and its stub, and through any obstacle it may cross that
/// holds one of the ports `excused` (see `holds_port`), as every route through that port does:
/// those of the route the host's search finds alone, which the host's most often are. An
/// obstacle that holds only a stub, a route can turn before.
fn crossings(
    arrow: &Avoid,
    path: &[[f64; 2]],
    ports: [Port; 2],
    excused: &[Port],
    obstacles: &[Obstacle],
) -> (usize, usize) {
    let [left, top, right, bottom] = path.iter().fold(
        [f64::INFINITY, f64::INFINITY, -f64::INFINITY, -f64::INFINITY],
        |[left, top, right, bottom], &[x, y]| {
            [left.min(x), top.min(y), right.max(x), bottom.max(y)]
        },
    );
    let legs = ports.map(|port| manhattan(port.point, port.stub));
    let last = path.len().saturating_sub(2);
    let mut crossed = (0, 0);
    for obstacle in obstacles {
        let rect = obstacle.rect;
        if !(rect.x < right && left < rect.x + rect.w && rect.y < bottom && top < rect.y + rect.h) {
            continue;
        }
        let may = may_cross(arrow, obstacle);
        if may && holds_port(&rect, excused) {
            continue;
        }
        let [from, to] = arrow.objects.map(|object| object == Some(obstacle.id));
        let crosses = path.windows(2).enumerate().any(|(index, segment)| {
            let ([ax, ay], [bx, by]) = (segment[0], segment[1]);
            let length = (bx - ax).hypot(by - ay);
            let start = if from && index == 0 { legs[0] } else { 0. };
            let end = if to && index == last {
                length - legs[1]
            } else {
                length
            };
            let at = |along: f64| {
                let share = along / length;
                [ax + (bx - ax) * share, ay + (by - ay) * share]
            };
            start < end && through(at(start), at(end), rect)
        });
        if crosses {
            if may {
                crossed.1 += 1;
            } else {
                crossed.0 += 1;
            }
        }
    }
    crossed
}

/// The ports `item`'s ends could have on the host, given the bounds of its route there: of its
/// assigned ones, every side's own, and every side's moved along it into the bounds, those that
/// lie in them.
fn bounded_ports(item: &Item, assigned: Option<[Port; 2]>) -> [Vec<Port>; 2] {
    let bounds = item.arrow.frame;
    [0, 1].map(|end| {
        let (own, other) = (item.arrow.ends[end], item.arrow.ends[1 - end].aim());
        let sides = item.candidates[end].iter().flat_map(|&port| {
            let along = if port.heading % 2 == 0 {
                clamp(port.point[1], bounds.y, bounds.y + bounds.h)
            } else {
                clamp(port.point[0], bounds.x, bounds.x + bounds.w)
            };
            let slid = end_port(own, port.heading, Some(along), other).map(|slid| Port {
                cost: port.cost,
                ..slid
            });
            [Some(port), slid]
        });
        let mut ports: Vec<Port> = Vec::new();
        for port in assigned
            .map(|ports| ports[end])
            .into_iter()
            .chain(sides.flatten())
        {
            if within(bounds, port.point)
                && !ports.iter().any(|kept| {
                    kept.heading == port.heading && manhattan(kept.point, port.point) < 0.01
                })
            {
                ports.push(port);
            }
        }
        ports
    })
}

/// Whether the segment from `a` to `b` runs through the inside of `rect`.
fn through(a: [f64; 2], b: [f64; 2], rect: Frame) -> bool {
    let (mut low, mut high) = (0., 1.);
    for (axis, min, size) in [(0, rect.x, rect.w), (1, rect.y, rect.h)] {
        let (min, max) = (min + EPSILON, min + size - EPSILON);
        let (from, delta) = (a[axis], b[axis] - a[axis]);
        if delta == 0. {
            if !(from > min && from < max) {
                return false;
            }
        } else {
            // The part of the segment between the two lines of this axis.
            let (enter, leave) = ((min - from) / delta, (max - from) / delta);
            low = enter.min(leave).max(low);
            high = enter.max(leave).min(high);
        }
    }
    low < high
}

/// The way each arrow's diagram reads, as a heading: that of the smallest group holding both of
/// its ends that sets one, else of the smallest holding its tail, else the board's. The board
/// reads the way the arrows between groups mostly point, else all arrows between two objects.
fn flows(arrows: &[Avoid], links: &[Link], regions: &[Region]) -> Vec<Heading> {
    let mut by_area: Vec<&Region> = regions.iter().collect();
    by_area.sort_by(|a, b| {
        (a.frame.w * a.frame.h)
            .total_cmp(&(b.frame.w * b.frame.h))
            .then(a.id.cmp(b.id))
    });
    let innermost = |id: &str| {
        by_area
            .iter()
            .find(|region| region.members.contains(id))
            .map(|region| region.id)
    };
    let (mut sx, mut sy) = (0., 0.);
    for across in [true, false] {
        if !(sx == 0. && sy == 0.) {
            continue;
        }
        for link in links {
            let [Some(a), Some(b)] = link.objects else {
                continue;
            };
            if a == b || (across && (regions.is_empty() || innermost(a) == innermost(b))) {
                continue;
            }
            let ([ax, ay], [bx, by]) = (link.aims[0].middle(), link.aims[1].middle());
            sx += bx - ax;
            sy += by - ay;
        }
    }
    let board = match (sx.abs() >= sy.abs(), sx >= 0., sy >= 0.) {
        (true, true, _) => 0,
        (true, false, _) => 2,
        (false, _, true) => 1,
        (false, _, false) => 3,
    };
    let flowing = || {
        by_area
            .iter()
            .copied()
            .filter(|region| region.flow.is_some())
    };
    arrows
        .iter()
        .map(|arrow| {
            let [from, to] = arrow
                .objects
                .map(|id| move |region: &&Region| id.is_some_and(|id| region.members.contains(id)));
            flowing()
                .find(|region| from(region) && to(region))
                .or_else(|| flowing().find(from))
                .and_then(|region| region.flow)
                .unwrap_or(board)
        })
        .collect()
}

fn prepare<'a>(arrow: &'a Avoid<'a>, flow: Heading, obstacles: &[Obstacle]) -> Item<'a> {
    let [from, to] = arrow.ends;
    let extra = arrow
        .ends
        .into_iter()
        .zip(arrow.objects)
        .filter(|(_, object)| {
            object.is_none_or(|id| obstacles.iter().all(|obstacle| obstacle.id != id))
        })
        .filter_map(|(end, _)| own_box(end))
        .map(|rect| grown(rect, MARGIN))
        .collect();
    let sides = |end: Target, other: Target, source: bool| {
        (0..4)
            .filter_map(|heading| {
                let mut port = end_port(end, heading, None, other.aim())?;
                port.cost = side_cost(heading, own_box(end), other.aim(), flow, source);
                Some(port)
            })
            .collect()
    };
    Item {
        arrow,
        candidates: [sides(from, to, true), sides(to, from, false)],
        extra,
    }
}

/// Whether `arrow`'s route may cross `obstacle`, as on the host: one, not its ends, that holds the
/// middle of one of its ends or lies inside an end's box.
fn may_cross(arrow: &Avoid, obstacle: &Obstacle) -> bool {
    let rect = obstacle.rect;
    !arrow.objects.contains(&Some(obstacle.id))
        && arrow.ends.into_iter().any(|end| {
            rect.contains(end.aim().middle())
                || own_box(end).is_some_and(|own| {
                    rect.x >= own.x
                        && rect.x + rect.w <= own.x + own.w
                        && rect.y >= own.y
                        && rect.y + rect.h <= own.y + own.h
                })
        })
}

/// The obstacles that `arrow`'s route may cross, as they are: see `may_cross`. Each search finds
/// them afresh, so that no arrow keeps a list that grows with the board.
fn exemptions(arrow: &Avoid, obstacles: &[Obstacle]) -> Vec<Frame> {
    obstacles
        .iter()
        .filter(|obstacle| may_cross(arrow, obstacle))
        .map(|obstacle| obstacle.rect)
        .collect()
}

/// The port on `end`'s side `heading`, at `along` it, else lined up with `other` where their
/// extents overlap, else in the side's middle. A code line's end has only its left and right
/// ports, at its row, and a free point is its own port every way.
fn end_port(end: Target, heading: Heading, along: Option<f64>, other: Frame) -> Option<Port> {
    let (rect, ellipse) = match end {
        Target::Point(point) => {
            return Some(Port {
                point,
                stub: point,
                heading,
                cost: 0.,
            });
        }
        Target::Row { rect, y } => {
            let x = |by: f64| match heading {
                0 => rect.x + rect.w + by,
                2 => rect.x - by,
                _ => f64::NAN,
            };
            return heading.is_multiple_of(2).then(|| Port {
                point: [x(ARROW_GAP), y],
                stub: [x(MARGIN), y],
                heading,
                cost: 0.,
            });
        }
        Target::Outline { rect, ellipse } => (rect, ellipse),
    };
    let horizontal = heading.is_multiple_of(2);
    let sign = if heading < 2 { 1. } else { -1. };
    let (low, high, other_low, other_high) = if horizontal {
        (rect.y, rect.y + rect.h, other.y, other.y + other.h)
    } else {
        (rect.x, rect.x + rect.w, other.x, other.x + other.w)
    };
    let position = clamp(
        along
            .or_else(|| overlap_middle(low, high, other_low, other_high))
            .unwrap_or((low + high) / 2.),
        low + 4.,
        high - 4.,
    );
    let [mx, my] = rect.middle();
    let (origin, direction) = if horizontal {
        ([mx, position], [sign, 0.])
    } else {
        ([position, my], [0., sign])
    };
    let edge = boundary(rect, ellipse, origin, direction);
    let outside = |low: f64, high: f64| {
        if sign > 0. {
            high + MARGIN
        } else {
            low - MARGIN
        }
    };
    Some(Port {
        point: [
            edge[0] + direction[0] * ARROW_GAP,
            edge[1] + direction[1] * ARROW_GAP,
        ],
        stub: if horizontal {
            [outside(rect.x, rect.x + rect.w), position]
        } else {
            [position, outside(rect.y, rect.y + rect.h)]
        },
        heading,
        cost: 0.,
    })
}

/// What leaving (`source`) or entering an end by its side `heading` costs: nothing for a side
/// that faces the other end along the flow, or across the wider gap when the ends are not in flow
/// order; a little for another side that faces it, more for one that faces across, and a lot for
/// one that faces away, when any side faces the other end at all.
fn side_cost(
    heading: Heading,
    own: Option<Frame>,
    other: Frame,
    flow: Heading,
    source: bool,
) -> f64 {
    let Some(own) = own else {
        return 0.;
    };
    let gaps = [
        other.x - (own.x + own.w),
        other.y - (own.y + own.h),
        own.x - (other.x + other.w),
        own.y - (other.y + other.h),
    ];
    if !gaps.iter().any(|&gap| gap > 0.) {
        return 0.;
    }
    if gaps[heading].partial_cmp(&0.) != Some(Ordering::Greater) {
        return if gaps[(heading + 2) % 4] > 0. {
            U_TURN
        } else {
            SIDE_EXIT
        };
    }
    let preferred = if source { flow } else { (flow + 2) % 4 };
    if gaps[preferred] > 0. {
        return if heading == preferred { 0. } else { OFF_FLOW };
    }
    // The widest gap, the first of equals.
    let widest = (0..4)
        .filter(|&side| gaps[side] > 0.)
        .reduce(|widest, side| {
            if gaps[side] > gaps[widest] {
                side
            } else {
                widest
            }
        });
    if widest == Some(heading) {
        0.
    } else {
        OFF_AXIS
    }
}

/// The grid lines every search shares: the edges of obstacles grown by `MARGIN`, which `xs` and
/// `ys` hold, the middle of each wide channel between two of them, lines just outside groups, and
/// the ends' own lines.
fn base_lines(
    mut xs: Vec<f64>,
    mut ys: Vec<f64>,
    items: &[Item],
    obstacles: &[Obstacle],
    regions: &[Region],
) -> (Vec<f64>, Vec<f64>) {
    let mut midlines = |boxes: &[Frame], least: f64| {
        for a in boxes {
            let (right, below) = (a.x + a.w, a.y + a.h);
            let (mut next_x, mut next_y) = (f64::INFINITY, f64::INFINITY);
            for b in boxes {
                if b.x >= right && b.y < below && b.y + b.h > a.y {
                    next_x = next_x.min(b.x);
                }
                if b.y >= below && b.x < right && b.x + b.w > a.x {
                    next_y = next_y.min(b.y);
                }
            }
            if next_x.is_finite() && next_x - right > least {
                xs.push((right + next_x) / 2.);
            }
            if next_y.is_finite() && next_y - below > least {
                ys.push((below + next_y) / 2.);
            }
        }
    };
    let rects: Vec<Frame> = obstacles.iter().map(|obstacle| obstacle.rect).collect();
    midlines(&rects, 2. * MARGIN);
    let frames: Vec<Frame> = regions.iter().map(|region| region.frame).collect();
    midlines(&frames, 2. * REGION_CLEARANCE);
    for frame in &frames {
        xs.extend([
            frame.x - REGION_CLEARANCE,
            frame.x + frame.w + REGION_CLEARANCE,
        ]);
        ys.extend([
            frame.y - REGION_CLEARANCE,
            frame.y + frame.h + REGION_CLEARANCE,
        ]);
    }
    for item in items {
        for rect in &item.extra {
            xs.extend([rect.x, rect.x + rect.w]);
            ys.extend([rect.y, rect.y + rect.h]);
        }
        for end in item.arrow.ends {
            match end {
                Target::Point([x, y]) => {
                    xs.push(x);
                    ys.push(y);
                }
                Target::Row { rect, y } => {
                    xs.extend([rect.x - MARGIN, rect.x + rect.w + MARGIN]);
                    ys.push(y);
                }
                Target::Outline { .. } => {}
            }
        }
    }
    (xs, ys)
}

/// `values` sorted, without NaN or infinities, each within 0.01 of the one before merged into it.
fn grid_lines(mut values: Vec<f64>) -> Vec<f64> {
    values.retain(|value| value.is_finite());
    values.sort_by(f64::total_cmp);
    values.dedup_by(|value, kept| *value - *kept <= 0.01);
    values
}

/// The first of `values` at or past `value`, give or take `EPSILON`.
fn lower(values: &[f64], value: f64) -> usize {
    values.partition_point(|line| *line < value - EPSILON)
}

/// The first of `values` past `value`, give or take `EPSILON`.
fn upper(values: &[f64], value: f64) -> usize {
    values.partition_point(|line| *line <= value + EPSILON)
}

/// The grid a search runs on: what blocks each node and edge, and what running each edge costs
/// beyond its length. A node and the edges right of it and down from it share an index.
struct Grid<'a> {
    xs: &'a [f64],
    ys: &'a [f64],
    /// How many obstacles cover the node, the edge right of it, and the edge down from it.
    node: Vec<u16>,
    right: Vec<u16>,
    down: Vec<u16>,
    /// What each point of length of the edge right of or down from the node costs extra.
    right_factor: Vec<f32>,
    down_factor: Vec<f32>,
}

/// What a search knows of one (node, heading) state: 16 bytes. Only a state stamped with the
/// search's generation, waiting to be expanded, or the one after, expanded, is the search's own,
/// so that no search needs to clear what the one before it left.
#[derive(Clone, Copy, Default)]
struct State {
    best: f64,
    /// The state before it on its cheapest route, or `NO_STATE` at a start.
    parent: u32,
    stamp: u32,
}

const NO_STATE: u32 = u32::MAX;

/// What a search may run through and what it keeps out of.
#[derive(Clone, Copy)]
struct Keep<'k> {
    /// Obstacles, grown by `MARGIN`, that it may cross.
    exempt: &'k [Frame],
    /// End boxes, grown by `MARGIN`, that it keeps out of though nothing else does.
    extra: &'k [Frame],
    /// The insides of obstacles of `exempt` that it keeps out of all the same.
    walls: &'k [Frame],
    /// The insides of obstacles that the leg between a port and its stub, where a route leaves or
    /// enters its grid, may not run through: a port whose leg does is not one it can use.
    legs: &'k [Frame],
    /// The insides of obstacles that it may run through but pays `CROSSING` to enter, each time
    /// it enters one, its legs included, so that it crosses as few of them as it can.
    crossing: &'k [Frame],
    /// Whether a route may start or end at a port's early point (see `Port::early`) where it
    /// cannot at the port's stub, as the host's route can turn before it once moved apart from
    /// others: only a search inside the bounds of the host's route, which may have.
    early: bool,
}

/// The memory searches work in, passed from one to the next.
#[derive(Default)]
struct Scratch {
    states: Vec<State>,
    /// Even: a search's stamps are it and the odd number after it.
    generation: u32,
    heap: Heap,
}

impl<'a> Grid<'a> {
    fn new(xs: &'a [f64], ys: &'a [f64], obstacles: &[Obstacle], regions: &[Region]) -> Self {
        let count = xs.len() * ys.len();
        let mut grid = Self {
            xs,
            ys,
            node: vec![0; count],
            right: vec![0; count],
            down: vec![0; count],
            right_factor: vec![0.; count],
            down_factor: vec![0.; count],
        };
        for obstacle in obstacles {
            grid.cover(grown(obstacle.rect, MARGIN));
        }
        for region in regions {
            grid.soften(region.frame);
        }
        grid
    }

    fn index(&self, [x, y]: [f64; 2]) -> Option<usize> {
        let (i, j) = (lower(self.xs, x - 0.01), lower(self.ys, y - 0.01));
        (i < self.xs.len()
            && j < self.ys.len()
            && (self.xs[i] - x).abs() <= 0.01
            && (self.ys[j] - y).abs() <= 0.01)
            .then(|| j * self.xs.len() + i)
    }

    /// Blocks what lies inside `rect`; running along its edges, a tile's margin, costs `HUG` more.
    fn cover(&mut self, rect: Frame) {
        let (min_x, max_x, min_y, max_y) = (rect.x, rect.x + rect.w, rect.y, rect.y + rect.h);
        let (i0, i1) = (lower(self.xs, min_x), upper(self.xs, max_x));
        let (j0, j1) = (lower(self.ys, min_y), upper(self.ys, max_y));
        if i0 >= i1 || j0 >= j1 {
            return;
        }
        let nx = self.xs.len();
        for j in j0..j1 {
            let y = self.ys[j];
            let inside_y = y > min_y + EPSILON && y < max_y - EPSILON;
            let edge_y = (y - min_y).abs() < EPSILON || (y - max_y).abs() < EPSILON;
            for i in i0..i1 {
                let n = j * nx + i;
                let x = self.xs[i];
                let inside_x = x > min_x + EPSILON && x < max_x - EPSILON;
                if inside_x && inside_y {
                    self.node[n] = self.node[n].saturating_add(1);
                }
                if i + 1 < i1 {
                    if inside_y {
                        self.right[n] = self.right[n].saturating_add(1);
                    } else if edge_y {
                        self.right_factor[n] += HUG;
                    }
                }
                if j + 1 < j1 {
                    if inside_x {
                        self.down[n] = self.down[n].saturating_add(1);
                    } else if (x - min_x).abs() < EPSILON || (x - max_x).abs() < EPSILON {
                        self.down_factor[n] += HUG;
                    }
                }
            }
        }
    }

    /// Running along a group's border, or across its title band, costs more.
    fn soften(&mut self, frame: Frame) {
        let (min_x, max_x, min_y, max_y) = (frame.x, frame.x + frame.w, frame.y, frame.y + frame.h);
        let title = min_y + frame.h.min(TITLE_HEIGHT);
        let (i0, i1) = (
            lower(self.xs, min_x - BORDER_BAND),
            upper(self.xs, max_x + BORDER_BAND),
        );
        let (j0, j1) = (
            lower(self.ys, min_y - BORDER_BAND),
            upper(self.ys, max_y + BORDER_BAND),
        );
        if i0 >= i1 || j0 >= j1 {
            return;
        }
        let (nx, ny) = (self.xs.len(), self.ys.len());
        for j in j0..j1 {
            let y = self.ys[j];
            let along = (y - min_y).abs() < BORDER_BAND
                || (y - max_y).abs() < BORDER_BAND
                || (y - title).abs() < BORDER_BAND;
            let in_title = y > min_y && y < title;
            let below_top = j + 1 < ny && self.ys[j + 1] > min_y && y < max_y;
            for i in i0..i1 {
                let x = self.xs[i];
                let n = j * nx + i;
                if i + 1 < nx && self.xs[i + 1] > min_x && x < max_x {
                    if along {
                        self.right_factor[n] += BORDER;
                    }
                    if in_title {
                        self.right_factor[n] += TITLED;
                    }
                }
                if below_top && ((x - min_x).abs() < BORDER_BAND || (x - max_x).abs() < BORDER_BAND)
                {
                    self.down_factor[n] += BORDER;
                }
            }
        }
    }

    fn inside(rect: &Frame, x: f64, y: f64) -> bool {
        x > rect.x + EPSILON
            && x < rect.x + rect.w - EPSILON
            && y > rect.y + EPSILON
            && y < rect.y + rect.h - EPSILON
    }

    /// Whether more obstacles cover node `n` than the exempt ones a search may cross, or one of
    /// the boxes or walls it keeps out of holds it.
    fn node_blocked(&self, n: usize, keep: Keep) -> bool {
        let count = usize::from(self.node[n]);
        if count == 0 && keep.extra.is_empty() {
            return false;
        }
        if count > 0 && keep.exempt.is_empty() {
            return true;
        }
        let nx = self.xs.len();
        let (x, y) = (self.xs[n % nx], self.ys[n / nx]);
        let held = |rect: &&Frame| Self::inside(rect, x, y);
        // A wall is inside an exempt obstacle's margin, so only a covered node can be in one.
        (count > 0
            && (count > keep.exempt.iter().filter(held).count()
                || keep.walls.iter().any(|rect| held(&rect))))
            || keep.extra.iter().any(|rect| held(&rect))
    }

    /// Whether more obstacles cover the edge right of (`horizontal`) or down from node `n` than
    /// the exempt ones a search may cross, or it runs in one of the boxes or through one of the
    /// walls it keeps out of.
    fn edge_blocked(&self, n: usize, horizontal: bool, keep: Keep) -> bool {
        let count = usize::from(if horizontal {
            self.right[n]
        } else {
            self.down[n]
        });
        if count == 0 && keep.extra.is_empty() {
            return false;
        }
        if count > 0 && keep.exempt.is_empty() {
            return true;
        }
        let nx = self.xs.len();
        let (i, j) = (n % nx, n / nx);
        // The edge's position across it, and its extent along it.
        let (across, [low, high]) = if horizontal {
            (self.ys[j], [self.xs[i], self.xs[i + 1]])
        } else {
            (self.xs[i], [self.ys[j], self.ys[j + 1]])
        };
        let sides = |rect: &Frame| {
            if horizontal {
                ([rect.y, rect.y + rect.h], [rect.x, rect.x + rect.w])
            } else {
                ([rect.x, rect.x + rect.w], [rect.y, rect.y + rect.h])
            }
        };
        let spans = |rect: &&Frame| {
            let ([first, last], [start, end]) = sides(rect);
            across > first + EPSILON
                && across < last - EPSILON
                && low >= start - EPSILON
                && high <= end + EPSILON
        };
        let cuts = |rect: &Frame| {
            let ([first, last], [start, end]) = sides(rect);
            across > first + EPSILON
                && across < last - EPSILON
                && low < end - EPSILON
                && high > start + EPSILON
        };
        (count > 0
            && (count > keep.exempt.iter().filter(spans).count() || keep.walls.iter().any(cuts)))
            || keep.extra.iter().any(|rect| spans(&rect))
    }

    /// The cheapest route for `item` from one of `starts` to one of `goals`, within `REACH` of its
    /// ends, else anywhere on the grid, as the host searches.
    fn search(
        &self,
        scratch: &mut Scratch,
        item: &Item,
        obstacles: &[Obstacle],
        starts: &[Port],
        goals: &[Port],
    ) -> Option<Chosen> {
        let [from, to] = item.arrow.ends;
        let (a, b) = (from.aim(), to.aim());
        let near = [
            lower(self.xs, a.x.min(b.x) - REACH),
            upper(self.xs, (a.x + a.w).max(b.x + b.w) + REACH),
            lower(self.ys, a.y.min(b.y) - REACH),
            upper(self.ys, (a.y + a.h).max(b.y + b.h) + REACH),
        ];
        let whole = [0, self.xs.len(), 0, self.ys.len()];
        let exempt: Vec<Frame> = exemptions(item.arrow, obstacles)
            .into_iter()
            .map(|rect| grown(rect, MARGIN))
            .collect();
        let keep = Keep {
            exempt: &exempt,
            extra: &item.extra,
            walls: &[],
            legs: &[],
            crossing: &[],
            early: false,
        };
        self.search_in(scratch, keep, starts, goals, near)
            .or_else(|| self.search_in(scratch, keep, starts, goals, whole))
    }

    /// The cheapest route for `item` from one of `starts` to one of `goals` that keeps inside its
    /// bounds, as `keep` lets it.
    fn search_inside(
        &self,
        scratch: &mut Scratch,
        item: &Item,
        keep: Keep,
        starts: &[Port],
        goals: &[Port],
    ) -> Option<Chosen> {
        let bounds = item.arrow.frame;
        let window = [
            lower(self.xs, bounds.x),
            upper(self.xs, bounds.x + bounds.w),
            lower(self.ys, bounds.y),
            upper(self.ys, bounds.y + bounds.h),
        ];
        self.search_in(scratch, keep, starts, goals, window)
    }

    /// The cheapest route from a start port's stub to a goal port's stub through the nodes in
    /// `window`, from its first column to before its second and from its first row to before its
    /// last, by A* over (node, heading) states that never turn back, as the host searches: each
    /// point of length costs one and its edge's extra, each turn `BEND`, a port its cost and its
    /// stub's length, and entering one of `keep`'s crossing tiles `CROSSING`. It may cross and
    /// keeps out of what `keep` says. The route's ports are those it was found between, each with
    /// the stub it used.
    fn search_in(
        &self,
        scratch: &mut Scratch,
        keep: Keep,
        starts: &[Port],
        goals: &[Port],
        [i0, i1, j0, j1]: [usize; 4],
    ) -> Option<Chosen> {
        #[cfg(test)]
        SEARCHES.set(SEARCHES.get() + 1);
        if i0 >= i1 || j0 >= j1 {
            return None;
        }
        let nx = self.xs.len();
        let columns = i1 - i0;
        // A state's place in `scratch`: its node within the window, and its heading.
        let state_of = |n: usize, heading: Heading| {
            let (i, j) = (n % nx, n / nx);
            (i >= i0 && i < i1 && j >= j0 && j < j1)
                .then(|| ((j - j0) * columns + i - i0) * 4 + heading)
        };
        let node_of = |state: usize| {
            let node = state >> 2;
            (j0 + node / columns) * nx + i0 + node % columns
        };
        let place = |n: usize| [self.xs[n % nx], self.ys[n / nx]];
        // Where a route can leave or enter `port`: at its stub's node, and at its early point's
        // where `keep` lets it and the stub's node is blocked or in a tile it pays to cross, as
        // that port with its stub there, so long as the leg between the port and that node runs
        // through none of `keep`'s legs.
        let node = |port: &Port| {
            let usable = |port: Port| {
                let n = self.index(port.stub)?;
                let leg = port.point != port.stub;
                (state_of(n, port.heading).is_some()
                    && !self.node_blocked(n, keep)
                    && !(leg
                        && keep
                            .legs
                            .iter()
                            .any(|&rect| through(port.point, port.stub, rect))))
                .then_some((n, port))
            };
            let stub = usable(*port);
            let [x, y] = port.stub;
            let crossed = keep.crossing.iter().any(|rect| Grid::inside(rect, x, y));
            let early = (keep.early && (stub.is_none() || crossed))
                .then(|| {
                    usable(Port {
                        stub: port.early(),
                        ..*port
                    })
                })
                .flatten();
            [stub, early]
        };
        // What entering the tiles it pays to cross costs, on the way from `from` to `to`.
        let entering = |from: [f64; 2], to: [f64; 2]| {
            let entered = keep
                .crossing
                .iter()
                .filter(|&&rect| !Grid::inside(&rect, from[0], from[1]) && through(from, to, rect));
            CROSSING * entered.count() as f64
        };
        let goal_nodes: Vec<(usize, Port, f64)> = goals
            .iter()
            .flat_map(node)
            .flatten()
            .map(|(n, goal)| (n, goal, entering(goal.stub, goal.point)))
            .collect();
        if goal_nodes.is_empty() {
            return None;
        }
        let estimate = |[x, y]: [f64; 2]| {
            goal_nodes
                .iter()
                .map(|(_, goal, _)| manhattan(goal.stub, [x, y]))
                .fold(f64::INFINITY, f64::min)
        };
        let Scratch {
            states,
            generation,
            heap,
        } = scratch;
        let count = columns * (j1 - j0) * 4;
        if states.len() < count {
            states.resize(count, State::default());
        }
        *generation = generation.wrapping_add(2);
        if *generation == 0 {
            states.fill(State::default());
            *generation = 2;
        }
        let (open, done) = (*generation, *generation + 1);
        let seen = |state: &State| state.stamp == open || state.stamp == done;
        heap.0.clear();
        let mut opened: Vec<(usize, Port)> = Vec::new();
        for (n, start) in starts.iter().flat_map(node).flatten() {
            let Some(state) = state_of(n, start.heading) else {
                continue;
            };
            // A start in a tile it pays to cross enters it too.
            let held = keep
                .crossing
                .iter()
                .filter(|&&rect| Grid::inside(&rect, start.point[0], start.point[1]));
            let cost = start.cost
                + manhattan(start.point, start.stub)
                + entering(start.point, start.stub)
                + CROSSING * held.count() as f64;
            if seen(&states[state]) && states[state].best <= cost {
                continue;
            }
            states[state] = State {
                best: cost,
                parent: NO_STATE,
                stamp: open,
            };
            opened.push((state, start));
            heap.push(state, cost + estimate(place(n)));
        }
        let mut finish: Option<(usize, Port, f64)> = None;
        while let Some(state) = heap.pop() {
            let cost = states[state].best;
            if finish.is_some_and(|(_, _, total)| cost >= total) {
                break;
            }
            if states[state].stamp != open {
                // Expanded already, from a cheaper entry.
                continue;
            }
            states[state].stamp = done;
            let (n, heading) = (node_of(state), state & 3);
            for &(_, goal, entered) in goal_nodes.iter().filter(|(goal, ..)| *goal == n) {
                let turn = if heading == (goal.heading + 2) % 4 {
                    0.
                } else {
                    BEND
                };
                let total = cost + turn + goal.cost + manhattan(goal.point, goal.stub) + entered;
                if finish.is_none_or(|(_, _, best)| total < best) {
                    finish = Some((state, goal, total));
                }
            }
            let (i, j) = (n % nx, n / nx);
            let [x, y] = place(n);
            for direction in 0..4 {
                if direction == (heading + 2) % 4 {
                    continue;
                }
                let (ni, nj) = match direction {
                    0 => (i + 1, j),
                    1 => (i, j + 1),
                    2 => (i.wrapping_sub(1), j),
                    _ => (i, j.wrapping_sub(1)),
                };
                if ni < i0 || ni >= i1 || nj < j0 || nj >= j1 {
                    continue;
                }
                let next = nj * nx + ni;
                let horizontal = direction % 2 == 0;
                let edge = n.min(next);
                let covered = self.node[next]
                    | if horizontal {
                        self.right[edge]
                    } else {
                        self.down[edge]
                    };
                if (covered != 0 || !keep.extra.is_empty())
                    && (self.edge_blocked(edge, horizontal, keep) || self.node_blocked(next, keep))
                {
                    continue;
                }
                let [next_x, next_y] = place(next);
                let factor = if horizontal {
                    self.right_factor[edge]
                } else {
                    self.down_factor[edge]
                };
                let mut step = ((next_x - x).abs() + (next_y - y).abs()) * (1. + f64::from(factor));
                if direction != heading {
                    step += BEND;
                }
                let next_cost = cost + step + entering([x, y], [next_x, next_y]);
                let next_state = ((nj - j0) * columns + ni - i0) * 4 + direction;
                if seen(&states[next_state]) && states[next_state].best <= next_cost {
                    continue;
                }
                states[next_state] = State {
                    best: next_cost,
                    parent: state as u32,
                    stamp: open,
                };
                heap.push(next_state, next_cost + estimate([next_x, next_y]));
            }
        }
        let (mut state, goal, _) = finish?;
        let mut nodes = vec![node_of(state)];
        while states[state].parent != NO_STATE {
            state = states[state].parent as usize;
            nodes.push(node_of(state));
        }
        let start = opened.iter().rev().find(|(opened, _)| *opened == state)?.1;
        let mut path = Vec::with_capacity(nodes.len() + 2);
        path.push(start.point);
        path.extend(nodes.iter().rev().map(|&n| place(n)));
        path.push(goal.point);
        Some(Chosen {
            ports: [start, goal],
            path,
        })
    }
}

/// The binary min-heap of states by priority that the host's search uses: its order among equal
/// priorities, on which the route the search finds depends, is the host's.
#[derive(Default)]
struct Heap(Vec<(usize, f64)>);

impl Heap {
    fn push(&mut self, state: usize, priority: f64) {
        let items = &mut self.0;
        items.push((state, priority));
        let mut child = items.len() - 1;
        while child > 0 {
            let parent = (child - 1) / 2;
            if priority.partial_cmp(&items[parent].1) != Some(Ordering::Less) {
                break;
            }
            items[child] = items[parent];
            child = parent;
        }
        items[child] = (state, priority);
    }

    fn pop(&mut self) -> Option<usize> {
        let items = &mut self.0;
        let top = *items.first()?;
        let last = items.pop()?;
        // `last` sinks from the root as a hole, the smaller child moving up into it at each level.
        let mut hole = 0;
        loop {
            let child = 2 * hole + 1;
            if child >= items.len() {
                break;
            }
            let (mut smallest, mut least) = (hole, last.1);
            if items[child].1 < least {
                (smallest, least) = (child, items[child].1);
            }
            if child + 1 < items.len() && items[child + 1].1 < least {
                smallest = child + 1;
            }
            if smallest == hole {
                break;
            }
            items[hole] = items[smallest];
            hole = smallest;
        }
        if !items.is_empty() {
            items[hole] = last;
        }
        Some(top.0)
    }
}

/// Each arrow's two ports. A side one arrow ends on keeps its port; a side that several share
/// spreads them `PARALLEL_SPACING` apart, closer on a short side, around its middle, in the order in
/// which their routes head along it. A code line's end and a free point keep theirs.
fn assign_ports(items: &[Item], chosen: &[Option<Chosen>]) -> Vec<Option<[Port; 2]>> {
    struct Member {
        item: usize,
        end: usize,
        key: f64,
        tie: f64,
    }
    let mut assigned: Vec<Option<[Port; 2]>> = chosen
        .iter()
        .map(|chosen| Some(chosen.as_ref()?.ports))
        .collect();
    let mut sides: Vec<((&str, Heading), Vec<Member>)> = Vec::new();
    let mut seen: HashMap<(&str, Heading), usize> = HashMap::new();
    for (index, (item, chosen)) in items.iter().zip(chosen).enumerate() {
        let Some(chosen) = chosen else {
            continue;
        };
        // The route as the host draws it.
        let path = simplified(chosen.path.clone());
        for end in 0..2 {
            let (Target::Outline { .. }, Some(object)) =
                (item.arrow.ends[end], item.arrow.objects[end])
            else {
                continue;
            };
            let port = chosen.ports[end];
            // Where the route heads along the side once it has left it: the end of its second
            // segment, else its far end.
            let last = path.len() - 1;
            let toward = match (end, path.len() > 2) {
                (0, true) => path[2],
                (0, false) => path[last],
                (_, true) => path[last - 2],
                (_, false) => path[0],
            };
            let other = item.arrow.ends[1 - end].aim().middle();
            let axis = usize::from(port.heading % 2 == 0);
            let key = (object, port.heading);
            let slot = *seen.entry(key).or_insert_with(|| {
                sides.push((key, Vec::new()));
                sides.len() - 1
            });
            sides[slot].1.push(Member {
                item: index,
                end,
                key: toward[axis],
                tie: other[axis],
            });
        }
    }
    for ((_, heading), mut members) in sides {
        if members.len() < 2 {
            continue;
        }
        members.sort_by(|a, b| {
            a.key
                .total_cmp(&b.key)
                .then(a.tie.total_cmp(&b.tie))
                .then(items[a.item].arrow.id.cmp(items[b.item].arrow.id))
                .then(a.end.cmp(&b.end))
        });
        let first = &members[0];
        let Some(rect) = own_box(items[first.item].arrow.ends[first.end]) else {
            continue;
        };
        let (low, high) = if heading % 2 == 0 {
            (rect.y, rect.y + rect.h)
        } else {
            (rect.x, rect.x + rect.w)
        };
        let length = high - low;
        let pad = (length / 4.).min(16.);
        let count = members.len() as f64;
        let spacing = ((length - 2. * pad) / (count - 1.)).min(PARALLEL_SPACING);
        let center = (low + high) / 2.;
        for (rank, member) in members.iter().enumerate() {
            let Some(ports) = assigned[member.item].as_mut() else {
                continue;
            };
            let ends = items[member.item].arrow.ends;
            let along = center + (rank as f64 - (count - 1.) / 2.) * spacing;
            if let Some(port) = end_port(
                ends[member.end],
                heading,
                Some(along),
                ends[1 - member.end].aim(),
            ) {
                ports[member.end] = Port {
                    cost: ports[member.end].cost,
                    ..port
                };
            }
        }
    }
    assigned
}
