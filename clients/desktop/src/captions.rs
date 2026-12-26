//! Where the caption of an arrow goes that would hide a tile on its arrow, or has no room there: to the
//! nearest free place, at the end of a dashed line from the arrow, as on the host.

use super::board_view::BoardView;
use super::{CAPTION_CLEARANCE, CAPTION_HEIGHT, GROUP_HEADER, artwork, chip_spot, chip_width, drawing, gap};
use crate::palette::tint;
use easl_desktop::{BoardObject, Frame, Kind};
use gpui::{Canvas, PathBuilder, px};
use std::collections::HashMap;

/// How far from its arrow a caption goes at most. All here is in board units: a caption keeps its place and
/// its size on the board at every zoom.
pub(super) const REACH: f32 = 160.;
/// The space around a caption, and how far apart the places are that it tries.
const MARGIN: f32 = 4.;
const STEP: f32 = 6.;
/// Where on its arrow's longest segment the line to a caption may start: elsewhere than in the middle, to get
/// past another caption.
const STARTS: [f32; 3] = [0.5, 0.2, 0.8];

/// `[left, top, width, height]` from the left top of the arrow's frame.
pub(super) type Chip = [f32; 4];

/// A caption that is not on its arrow.
#[derive(Clone, Copy, Debug)]
pub(super) struct Aside {
    pub(super) chip: Chip,
    start: f32,
}

/// The part of the board that `chip` covers, for an arrow in `frame`.
pub(super) fn bounds(chip: Chip, frame: Frame) -> Frame {
    let [x, y, w, h] = chip.map(f64::from);
    Frame { x: frame.x + x, y: frame.y + y, w, h }
}

/// The longest segment of an arrow's line.
fn longest(line: impl Iterator<Item = [[f32; 2]; 2]>) -> Option<([[f32; 2]; 2], f32)> {
    line.map(|[a, b]| ([a, b], (b[0] - a[0]).hypot(b[1] - a[1]))).max_by(|a, b| a.1.total_cmp(&b.1)).filter(|(_, length)| *length > 0.01)
}

/// The `alpha` of a line that is thinner than a pixel at `zoom`, but drawn as wide as one.
pub(super) fn faded(alpha: u8, zoom: f32) -> u8 {
    (f32::from(alpha) * zoom.min(1.)) as u8
}

fn along([a, b]: [[f32; 2]; 2], part: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * part, a[1] + (b[1] - a[1]) * part]
}

/// The dashed line from the arrow with the points `line`, in `frame` on screen, to its caption.
pub(super) fn leader(line: &[[f32; 2]], frame: Frame, aside: Aside, zoom: f32, color: u32) -> Option<Canvas<()>> {
    let from = along(longest(line.windows(2).map(|pair| [pair[0], pair[1]]))?.0, aside.start);
    let [x, y, w, h] = aside.chip.map(|side| side * zoom);
    let to = [from[0].clamp(x, x + w), from[1].clamp(y, y + h)];
    let dash = px((3. * zoom).max(1.));
    Some(artwork(frame, 0., move |origin, window| {
        let mut line = PathBuilder::stroke(px(zoom.max(1.))).dash_array(&[dash, dash]);
        let [from, to] = [from, to].map(|[x, y]| gpui::point(origin.x + px(x), origin.y + px(y)));
        line.move_to(from);
        line.line_to(to);
        if let Ok(line) = line.build() {
            window.paint_path(line, tint(color, faded(0xb0, zoom)));
        }
    }))
}

/// The captions of a board that are not on their arrows.
pub(super) struct Captions(HashMap<usize, Aside>);

/// What is around an arrow, from the left top of its frame.
struct Around {
    solid: Vec<Chip>,
    lines: Vec<[[f32; 2]; 2]>,
}

impl Around {
    fn new(objects: &[BoardObject], index: &BoardView, at: usize) -> Self {
        let own = objects[at].frame;
        let reach = f64::from(REACH);
        let near = Frame { x: own.x - reach, y: own.y - reach, w: own.w + 2. * reach, h: own.h + 2. * reach };
        let mut around = Self { solid: Vec::new(), lines: Vec::new() };
        for other in index.query(|bounds| bounds.overlaps(near.into())) {
            let object = &objects[other];
            let Some(frame) = object.drawable_frame() else { continue };
            if let Some(arrow) = object.arrow() {
                around.lines.extend(arrow.path().windows(2).map(|pair| [pair[0], pair[1]].map(|[x, y]| {
                    [(x - own.x) as f32, (y - own.y) as f32]
                })));
                continue;
            }
            // An arrow in a tile or a shape has it behind its caption too.
            let holds = frame.x <= own.x && frame.y <= own.y
                && frame.x + frame.w >= own.x + own.w && frame.y + frame.h >= own.y + own.h;
            let frame = match object.kind {
                Kind::Group => Frame { h: frame.h.min(GROUP_HEADER), ..frame },
                _ if holds || drawing(&object.kind) && object.is_ink() => continue,
                _ => frame,
            };
            around.solid.push([frame.x - own.x, frame.y - own.y, frame.w, frame.h].map(|side| side as f32));
        }
        around
    }

    /// Whether a caption at `chip` hides nothing, with `margin` around it.
    fn free(&self, [x, y, w, h]: Chip, margin: f32) -> bool {
        !self.solid.iter().any(|&[left, top, width, height]| {
            left < x + w + margin && left + width > x - margin && top < y + h + margin && top + height > y - margin
        })
    }

    /// The nearest free place for a caption `width` wide beside the arrow's longest segment.
    fn spot(&self, frame: Frame, path: &[[f64; 2]], width: f32) -> Option<Aside> {
        let local = |[x, y]: [f64; 2]| [(x - frame.x) as f32, (y - frame.y) as f32];
        let ([a, b], length) = longest(path.windows(2).map(|pair| [local(pair[0]), local(pair[1])]))?;
        let [x, y] = [(b[0] - a[0]) / length, (b[1] - a[1]) / length];
        // Up, or else to the right.
        let out = if x.abs() < 0.01 { [1., 0.] } else if x > 0. { [y, -x] } else { [-y, x] };
        let half = [width / 2., CAPTION_HEIGHT as f32 / 2.];
        let deep = out[0].abs() * half[0] + out[1].abs() * half[1];
        let slack = (x.abs() * half[0] + y.abs() * half[1] - 8.).max(0.);
        let steps = ((REACH - 2. * deep - CAPTION_CLEARANCE) / STEP).max(0.) as usize;
        (0..=steps).flat_map(|step| [1., -1.].map(|side| (deep + CAPTION_CLEARANCE + step as f32 * STEP, side)))
            .flat_map(|(away, side)| STARTS.map(|start| (away, side, start)))
            .flat_map(|(away, side, start)| [0., 0.5, -0.5, 1., -1.].map(|part| (away, side, start, part * slack)))
            .find_map(|(away, side, start, shift)| {
                let from = along([a, b], start);
                let place = |away: f32, shift: f32| {
                    [from[0] + out[0] * away * side + x * shift, from[1] + out[1] * away * side + y * shift]
                };
                let [left, top] = place(away, shift);
                let chip = [left - half[0], top - half[1], width, 2. * half[1]];
                let clear = self.free(chip, MARGIN)
                    && self.lines.iter().all(|[a, b]| gap(chip, *a, *b) >= MARGIN)
                    && !self.solid.iter().any(|solid| gap(*solid, from, place(away - deep, 0.)) == 0.);
                clear.then_some(Aside { chip, start })
            })
    }
}

impl Captions {
    pub(super) fn get(&self, object: usize) -> Option<Aside> {
        self.0.get(&object).copied()
    }

    pub(super) fn new(objects: &[BoardObject], index: &BoardView) -> Self {
        let mut asides = HashMap::new();
        // The chips so far, on the board.
        let mut taken: Vec<Frame> = Vec::new();
        let mut homeless = Vec::new();
        for (at, object) in objects.iter().enumerate() {
            let Some((arrow, caption)) = object.arrow().and_then(|arrow| Some((arrow, arrow.caption()?))) else { continue };
            let Some(frame) = object.drawable_frame() else { continue };
            let width = chip_width(caption);
            let around = Around::new(objects, index, at);
            match chip_spot(frame, arrow.path(), width) {
                Some(chip) if around.free(chip, 0.) => taken.push(bounds(chip, frame)),
                _ => homeless.push((at, frame, arrow.path(), width, around)),
            }
        }
        for (at, frame, path, width, mut around) in homeless {
            around.solid.extend(taken.iter().map(|chip| {
                [chip.x - frame.x, chip.y - frame.y, chip.w, chip.h].map(|side| side as f32)
            }));
            if let Some(aside) = around.spot(frame, path, width) {
                taken.push(bounds(aside.chip, frame));
                asides.insert(at, aside);
            }
        }
        Self(asides)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use easl_desktop::Scene;
    use serde_json::json;

    fn board(arrows: &[f64]) -> Scene {
        let tile = |id: &str, frame: [f64; 4]| json!({
            "id": id, "type": "note", "z": 1, "rev": 1, "props": {},
            "frame": {"x": frame[0], "y": frame[1], "w": frame[2], "h": frame[3]},
        });
        let mut objects = vec![tile("obj_a", [0., 0., 300., 400.]), tile("obj_b", [340., 60., 300., 400.])];
        objects.extend(arrows.iter().enumerate().map(|(n, y)| json!({
            "id": format!("obj_arrow{n}"), "type": "arrow", "z": 2, "rev": 1, "frame": {"x": 300, "y": y, "w": 40, "h": 0},
            "props": {"from": {"point": [300, y]}, "to": {"point": [340, y]}, "label": "explains"},
        })));
        let snapshot = json!({"board": "brd_fixture", "root": "/fixture", "revision": 1, "objects": objects});
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    fn placed(scene: &Scene) -> Vec<Option<Frame>> {
        let index = BoardView::new(&scene.objects);
        let captions = index.captions(&scene.objects);
        (2..scene.objects.len()).map(|at| Some(bounds(captions.get(at)?.chip, scene.objects[at].frame))).collect()
    }

    /// Two tiles 40 px apart with an arrow across: its caption is wider than that.
    #[test]
    fn a_caption_without_room_on_its_arrow_goes_to_the_nearest_free_place() {
        let clear = |a: Frame, b: Frame| a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
        let scene = board(&[100., 130.]);
        let mut taken = vec![scene.objects[0].frame, scene.objects[1].frame];
        for chip in placed(&scene) {
            let chip = chip.expect("the caption has gone");
            assert!(taken.iter().all(|other| clear(chip, *other)) && chip.y + chip.h < 60., "{chip:?}");
            taken.push(chip);
        }
        // Far from any free place it stays off.
        assert_eq!(placed(&board(&[230.])), [None]);
    }
}
