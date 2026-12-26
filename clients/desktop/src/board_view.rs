use super::canvas_edit::Gesture;
use super::captions::{self, Captions};
use super::following::Following;
use super::{BODY_ZOOM, CAPTION_CLEARANCE, CAPTION_HEIGHT, arrow_reach, chip_width};
use easl_desktop::{BoardObject, Camera, Frame};
use std::{cell::{Ref, RefCell}, ops::Range};

#[derive(Clone, Copy)]
pub(super) struct Bounds {
    low: [f64; 2],
    high: [f64; 2],
}

impl From<Frame> for Bounds {
    fn from(frame: Frame) -> Self {
        Self { low: [frame.x, frame.y], high: [frame.x + frame.w, frame.y + frame.h] }
    }
}

impl Bounds {
    pub(super) fn viewport(camera: Camera, viewport: Frame) -> Option<Self> {
        if viewport.w <= 0. || viewport.h <= 0. {
            return None;
        }
        // Pad in screen pixels before inverting the camera to keep the margin at every zoom.
        let pad = arrow_reach(camera.zoom());
        Some(Self {
            low: camera.world([viewport.x - pad, viewport.y - pad]).map(f64::next_down),
            high: camera.world([viewport.x + viewport.w + pad, viewport.y + viewport.h + pad])
                .map(f64::next_up),
        })
    }

    pub(super) fn overlaps(self, other: Self) -> bool {
        self.low[0] <= other.high[0] && self.high[0] >= other.low[0]
            && self.low[1] <= other.high[1] && self.high[1] >= other.low[1]
    }

    fn union(self, other: Self) -> Self {
        Self {
            low: std::array::from_fn(|axis| self.low[axis].min(other.low[axis])),
            high: std::array::from_fn(|axis| self.high[axis].max(other.high[axis])),
        }
    }

    pub(super) fn with_path(mut self, path: &[[f64; 2]]) -> Self {
        for &point in path {
            self = self.union(Self { low: point, high: point });
        }
        self
    }

    fn arrow(mut self, object: &BoardObject, objects: &[BoardObject], by_id: &[usize]) -> Self {
        let Some(arrow) = object.arrow() else { return self };
        self = self.with_path(arrow.path());
        // Live code anchors change only Y, and a code row cannot leave its tile.
        arrow.with_code_anchors(|id, _| {
            if let Some(index) = index_of(objects, by_id, id) {
                let code = objects[index].frame;
                self.low[1] = self.low[1].min(code.y);
                self.high[1] = self.high[1].max(code.y + code.h);
            }
            None
        });
        if let Some(caption) = arrow.caption() {
            // The chip can sit beside any route segment, or at the end of a leader from one. Its maximum
            // world size is at `BODY_ZOOM`.
            let reach = (f64::from(chip_width(caption) + CAPTION_CLEARANCE) + CAPTION_HEIGHT)
                .max(f64::from(captions::REACH)) / BODY_ZOOM;
            for axis in 0..2 {
                let pad = reach + (self.high[axis] - self.low[axis]) * f64::from(f32::EPSILON) * 4.;
                self.low[axis] = (self.low[axis] - pad).next_down();
                self.high[axis] = (self.high[axis] + pad).next_up();
            }
        }
        self
    }
}

struct Entry {
    index: usize,
    bounds: Bounds,
}

struct Node {
    bounds: Bounds,
    children: Children,
}

enum Children {
    Leaves(Range<usize>),
    Split(usize, usize),
}

#[derive(Default)]
pub(super) struct BoardView {
    by_id: Vec<usize>,
    entries: Vec<Entry>,
    nodes: Vec<Node>,
    captions: RefCell<Captions>,
}

fn index_of(objects: &[BoardObject], by_id: &[usize], id: &str) -> Option<usize> {
    let at = by_id.binary_search_by(|&index| objects[index].id.as_str().cmp(id)).ok()?;
    Some(by_id[at])
}

impl BoardView {
    pub(super) fn new(objects: &[BoardObject]) -> Self {
        let mut by_id: Vec<_> = (0..objects.len()).collect();
        by_id.sort_unstable_by(|&a, &b| objects[a].id.cmp(&objects[b].id));
        let mut entries: Vec<_> = objects.iter().enumerate().filter_map(|(index, object)| {
            let bounds = Bounds::from(object.drawable_frame()?).arrow(object, objects, &by_id);
            Some(Entry { index, bounds })
        }).collect();
        let mut nodes = Vec::new();
        if !entries.is_empty() {
            Self::build(&mut nodes, &mut entries, 0);
        }
        Self { entries, nodes, by_id, captions: RefCell::default() }
    }

    /// The captions that are not on their arrows at `zoom`.
    pub(super) fn captions(&self, objects: &[BoardObject], zoom: f64) -> Ref<'_, Captions> {
        self.captions.borrow_mut().place(objects, self, zoom);
        self.captions.borrow()
    }

    fn build(nodes: &mut Vec<Node>, entries: &mut [Entry], start: usize) -> usize {
        let bounds = entries.iter().map(|entry| entry.bounds).reduce(Bounds::union).unwrap();
        let children = if entries.len() <= 8 {
            Children::Leaves(start..start + entries.len())
        } else {
            let axis = usize::from(bounds.high[1] - bounds.low[1] > bounds.high[0] - bounds.low[0]);
            let middle = entries.len() / 2;
            let center = |entry: &Entry| entry.bounds.low[axis] + entry.bounds.high[axis];
            entries.select_nth_unstable_by(middle, |a, b| center(a).total_cmp(&center(b)));
            let (left, right) = entries.split_at_mut(middle);
            Children::Split(Self::build(nodes, left, start), Self::build(nodes, right, start + middle))
        };
        let index = nodes.len();
        nodes.push(Node { bounds, children });
        index
    }

    fn search(&self, node: usize, overlaps: &mut impl FnMut(Bounds) -> bool, found: &mut Vec<usize>) {
        let node = &self.nodes[node];
        if !overlaps(node.bounds) {
            return;
        }
        match &node.children {
            Children::Leaves(range) => found.extend(self.entries[range.clone()].iter()
                .filter(|entry| overlaps(entry.bounds)).map(|entry| entry.index)),
            &Children::Split(left, right) => {
                self.search(left, overlaps, found);
                self.search(right, overlaps, found);
            }
        }
    }

    pub(super) fn query(&self, mut overlaps: impl FnMut(Bounds) -> bool) -> Vec<usize> {
        let mut found = Vec::new();
        if !self.nodes.is_empty() {
            self.search(self.nodes.len() - 1, &mut overlaps, &mut found);
        }
        found
    }

    pub(super) fn candidates(
        &self, objects: &[BoardObject], view: Bounds, preview: Option<&Gesture>, following: Option<&Following<'_>>,
    ) -> Vec<usize> {
        let mut found = self.query(|bounds| view.overlaps(bounds));
        if let Some(gesture) = preview {
            found.extend(gesture.affected().filter_map(|id| {
                let index = index_of(objects, &self.by_id, id)?;
                let object = &objects[index];
                let frame = object.drawable_frame()?;
                let shown = gesture.shown(object, frame);
                (shown != frame && view.overlaps(shown.into())).then_some(index)
            }));
        }
        if let Some(following) = following {
            found.extend(following.frames().filter(|&(_, frame)| view.overlaps(frame.into()))
                .filter_map(|(id, _)| index_of(objects, &self.by_id, id)));
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    pub(super) fn object<'a>(&self, objects: &'a [BoardObject], id: &str) -> Option<&'a BoardObject> {
        Some(&objects[index_of(objects, &self.by_id, id)?])
    }
}

pub(super) enum Paint<T> {
    Object(usize),
    Ink(T),
}

pub(super) fn paint_order<T>(objects: Vec<usize>, ink: Vec<(usize, T)>) -> impl Iterator<Item = Paint<T>> {
    let mut objects = objects.into_iter().peekable();
    let mut ink = ink.into_iter().peekable();
    std::iter::from_fn(move || {
        // A layer paints before its first stroke, even when that stroke is offscreen.
        if let Some((_, layer)) = ink.next_if(|(at, _)| objects.peek().is_none_or(|index| at <= index)) {
            Some(Paint::Ink(layer))
        } else {
            objects.next().map(Paint::Object)
        }
    })
}
