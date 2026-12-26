//! Where the caption of an arrow goes that would hide a tile on its arrow, or has no room there: to the
//! nearest free place, at the end of a dashed line from the arrow, as on the host. Without one it hides what is
//! right beside the arrow, but it is always there.

use super::board_view::BoardView;
use super::{CAPTION_CLEARANCE, GROUP_HEADER, artwork, chip_size, chip_spot, drawing, gap};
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

    /// What a caption at `chip` hides, with `margin` around it.
    fn under(&self, [x, y, w, h]: Chip, margin: f32) -> impl Iterator<Item = &Chip> {
        self.solid.iter().filter(move |&&[left, top, width, height]| {
            left < x + w + margin && left + width > x - margin && top < y + h + margin && top + height > y - margin
        })
    }

    fn free(&self, chip: Chip, margin: f32) -> bool {
        self.under(chip, margin).next().is_none()
    }

    fn hidden(&self, chip: Chip) -> usize {
        self.under(chip, 0.).count()
    }

    /// The nearest free place for a caption `size` large beside the arrow's longest segment, or else the one right
    /// beside it that hides the least, unless `on_line`, on the arrow itself, hides as little.
    fn spot(&self, frame: Frame, path: &[[f64; 2]], size: [f32; 2], on_line: Option<Chip>) -> Option<Aside> {
        let local = |[x, y]: [f64; 2]| [(x - frame.x) as f32, (y - frame.y) as f32];
        let ([a, b], length) = longest(path.windows(2).map(|pair| [local(pair[0]), local(pair[1])]))?;
        let [x, y] = [(b[0] - a[0]) / length, (b[1] - a[1]) / length];
        // Up, or else to the right.
        let out = if x.abs() < 0.01 { [1., 0.] } else if x > 0. { [y, -x] } else { [-y, x] };
        let half = size.map(|side| side / 2.);
        let deep = out[0].abs() * half[0] + out[1].abs() * half[1];
        let slack = (x.abs() * half[0] + y.abs() * half[1] - 8.).max(0.);
        let steps = ((REACH - 2. * deep - CAPTION_CLEARANCE) / STEP).max(0.) as usize;
        let spots = |steps: usize| {
            (0..=steps).flat_map(|step| [1., -1.].map(|side| (deep + CAPTION_CLEARANCE + step as f32 * STEP, side)))
                .flat_map(|(away, side)| STARTS.map(|start| (away, side, start)))
                .flat_map(|(away, side, start)| [0., 0.5, -0.5, 1., -1.].map(|part| (away, side, start, part * slack)))
                .map(|(away, side, start, shift)| {
                    let from = along([a, b], start);
                    let place = |away: f32, shift: f32| {
                        [from[0] + out[0] * away * side + x * shift, from[1] + out[1] * away * side + y * shift]
                    };
                    let [left, top] = place(away, shift);
                    let chip = [left - half[0], top - half[1], size[0], size[1]];
                    (Aside { chip, start }, from, place(away - deep, 0.))
                })
        };
        let clear = |(aside, from, edge): &(Aside, [f32; 2], [f32; 2])| {
            self.free(aside.chip, MARGIN)
                && self.lines.iter().all(|[a, b]| gap(aside.chip, *a, *b) >= MARGIN)
                && !self.solid.iter().any(|solid| gap(*solid, *from, *edge) == 0.)
        };
        spots(steps).find(clear).map(|(aside, ..)| aside).or_else(|| {
            let (hidden, aside) = spots(0).map(|(aside, ..)| (self.hidden(aside.chip), aside)).min_by_key(|(hidden, _)| *hidden)?;
            on_line.is_none_or(|chip| hidden < self.hidden(chip)).then_some(aside)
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
            let size = chip_size(caption);
            let around = Around::new(objects, index, at);
            match chip_spot(frame, arrow.path(), size) {
                Some(chip) if around.free(chip, 0.) => taken.push(bounds(chip, frame)),
                on_line => homeless.push((at, frame, arrow.path(), size, on_line, around)),
            }
        }
        for (at, frame, path, size, on_line, mut around) in homeless {
            around.solid.extend(taken.iter().map(|chip| {
                [chip.x - frame.x, chip.y - frame.y, chip.w, chip.h].map(|side| side as f32)
            }));
            let aside = around.spot(frame, path, size, on_line);
            taken.extend(aside.map(|aside| aside.chip).or(on_line).map(|chip| bounds(chip, frame)));
            asides.extend(aside.map(|aside| (at, aside)));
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
        // Far from any free place it hides one of the tiles, not both.
        let scene = board(&[230.]);
        let chip = placed(&scene)[0].expect("the caption has gone");
        assert!((190. ..270.).contains(&chip.y) && scene.objects[..2].iter().filter(|tile| !clear(chip, tile.frame)).count() == 1);
    }
}
