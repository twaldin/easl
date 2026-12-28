//! Where a new tile goes: in the free slot nearest what the user works on, by the host's rule
//! (`Board.place`). The host knows no window, so what opens here is placed here.

use super::{Viewer, canvas_edit::Drag, nav_history};
use easl_desktop::{Frame, Kind, Scene};
use gpui::Window;

/// The room kept between a new tile and what is around it.
pub(super) const GAP: f64 = 24.;
/// How far a slot beside a tile may be and still win for being in view.
const NEARBY: f64 = 600.;

#[derive(Clone, Copy)]
pub(super) enum Near {
    /// Beside this object: right of it, else below, left or above, whichever is closest.
    Tile(Frame),
    /// With its corner here, or as close to that as there is room.
    Corner([f64; 2]),
}

/// How a slot stands, least first: how much of it is out of view, how far it is, which side of its
/// anchor it is on and how far along that side, and then from the top left.
type Cost = [f64; 6];

fn cost(slot: Frame, near: Near, screen: Option<Frame>) -> Cost {
    let mut outside = screen.map_or(0., |screen| {
        if slot.x >= screen.x && slot.right() <= screen.right() && slot.y >= screen.y && slot.bottom() <= screen.bottom() {
            0.
        } else if !screen.intersects(slot) {
            4.
        } else if slot.y >= screen.y && slot.y < screen.bottom() {
            2.
        } else {
            3.
        }
    });
    let anchor = match near {
        Near::Corner([x, y]) => return [outside, 0., 0., (slot.x - x).hypot(slot.y - y), slot.y, slot.x],
        Near::Tile(anchor) => anchor,
    };
    let (dx, dy) = apart(slot, anchor);
    let distance = dx.hypot(dy).round();
    let (side, x, y) = if slot.x >= anchor.right() {
        (0., anchor.right() + GAP, anchor.y)
    } else if slot.y >= anchor.bottom() {
        (1., anchor.x, anchor.bottom() + GAP)
    } else if slot.right() <= anchor.x {
        (2., anchor.x - slot.w - GAP, anchor.y)
    } else {
        (3., anchor.x, anchor.y - slot.h - GAP)
    };
    if distance > NEARBY {
        outside = 5.;
    }
    [outside, distance, side, (slot.x - x).hypot(slot.y - y), slot.y, slot.x]
}

/// How far apart two frames are along each axis.
fn apart(a: Frame, b: Frame) -> (f64, f64) {
    ((b.x - a.right()).max(a.x - b.right()).max(0.), (b.y - a.bottom()).max(a.y - b.bottom()).max(0.))
}

/// The free slot of `[w, h]` nearest `near` that keeps `GAP` from everything in `taken`, in `view`
/// before out of it.
pub(super) fn free_slot([w, h]: [f64; 2], near: Near, taken: &[Frame], view: Option<Frame>) -> Frame {
    let anchor = match near {
        Near::Tile(frame) => frame,
        Near::Corner([x, y]) => Frame { x, y, w, h },
    };
    let mut blocked: Vec<_> = taken.iter()
        .map(|at| Frame { x: at.x - GAP, y: at.y - GAP, w: at.w + 2. * GAP, h: at.h + 2. * GAP })
        .collect();
    blocked.sort_by(|a, b| a.y.total_cmp(&b.y));
    let screen = view.filter(|view| view.w > 2. * GAP && view.h > 2. * GAP && view.intersects(anchor))
        .map(|view| Frame { x: view.x + GAP, y: view.y + GAP, w: view.w - 2. * GAP, h: view.h - 2. * GAP });
    let mut xs = vec![anchor.x.round(), (anchor.right() - w).round()];
    let mut ys = vec![anchor.y.round(), (anchor.bottom() - h).round()];
    for at in &blocked {
        xs.extend([at.right().ceil(), (at.x - w).floor()]);
        ys.extend([at.bottom().ceil(), (at.y - h).floor()]);
    }
    if let Some(screen) = screen {
        xs.extend([screen.x.ceil(), (screen.right() - w).floor()]);
        ys.extend([screen.y.ceil(), (screen.bottom() - h).floor()]);
    }
    // A slot is at least as far as its column and its row are.
    let ranked = |mut edges: Vec<f64>, least: &dyn Fn(f64) -> (f64, bool)| -> Vec<_> {
        edges.sort_by(f64::total_cmp);
        edges.dedup();
        edges.into_iter().map(|edge| {
            let (far, shown) = least(edge);
            (edge, far, if shown { 0. } else { 4. })
        }).collect()
    };
    let beside = matches!(near, Near::Tile(_));
    let mut xs = ranked(xs, &|x| {
        let slot = Frame { x, y: anchor.y, w, h };
        let far = if beside { apart(slot, anchor).0.round() } else { (x - anchor.x).abs() };
        (far, screen.is_none_or(|screen| x < screen.right() && x + w > screen.x))
    });
    // The closest column first: a slot found early spares most of the others.
    xs.sort_by(|a, b| a.1.total_cmp(&b.1));
    let ys = ranked(ys, &|y| {
        let slot = Frame { x: anchor.x, y, w, h };
        let far = if beside { apart(slot, anchor).1.round() } else { (y - anchor.y).abs() };
        (far, screen.is_none_or(|screen| y < screen.bottom() && y + h > screen.y))
    });
    let mut best: Option<(Cost, Frame)> = None;
    let distance = if beside { 1 } else { 3 };
    let worse = |best: &Option<(Cost, Frame)>, far: f64, outside: f64| {
        best.as_ref().is_some_and(|(cost, _)| outside > cost[0] || outside == cost[0] && far > cost[distance])
    };
    for &(x, far, outside) in &xs {
        if worse(&best, far, outside) {
            continue;
        }
        // Down the column, past what blocks it. A board has too many slots to try each on every tile.
        let mut above = blocked.iter().filter(|at| at.x < x + w && at.right() > x).peekable();
        let mut free_from = f64::NEG_INFINITY;
        for &(y, far, outside) in &ys {
            while let Some(at) = above.next_if(|at| at.y < y + h) {
                free_from = free_from.max(at.bottom());
            }
            if y < free_from || worse(&best, far, outside) {
                continue;
            }
            let slot = Frame { x, y, w, h };
            let cost = cost(slot, near, screen);
            if best.as_ref().is_none_or(|(least, _)| cost < *least) {
                best = Some((cost, slot));
            }
        }
    }
    // Right of the rightmost and below the lowest is always free.
    best.map_or(anchor, |(_, slot)| slot)
}

/// What a new tile keeps clear of: tiles, text, filled shapes and groups. A new tile goes inside
/// the group `entered`, and inside those around `at`, where the user asked for it.
pub(super) fn taken(scene: &Scene, entered: Option<&str>, at: Option<[f64; 2]>) -> Vec<Frame> {
    scene.on_board()
        .filter(|object| object.takes_room())
        .filter(|object| {
            object.kind != Kind::Group
                || entered != Some(&object.id) && !at.is_some_and(|at| object.frame.contains(at))
        })
        .map(|object| object.frame)
        .collect()
}

impl Viewer {
    /// What the window shows of the board, in board units, clear of the bars over it.
    pub(super) fn board_view(&self, window: &Window) -> Frame {
        let view = self.clear_of_chrome(self.viewport(window));
        let [x, y] = self.camera.world([view.x, view.y]);
        Frame { x, y, w: view.w / self.camera.zoom(), h: view.h / self.camera.zoom() }
    }

    /// Where a new tile of `size` goes: where its menu was opened, else beside the selected tile,
    /// which is also the one being typed in, else in the middle of the view.
    pub(super) fn new_tile_frame(&self, size: [f64; 2], window: &Window) -> Frame {
        let view = self.board_view(window);
        let here = self.here.take();
        let Some(scene) = &self.scene else {
            return Frame { x: view.x, y: view.y, w: size[0], h: size[1] };
        };
        let near = here.map(Near::Corner)
            .or_else(|| {
                let selected = scene.object(self.selection.single()?)?;
                (selected.takes_room() && selected.frame.intersects(view)).then_some(Near::Tile(selected.frame))
            })
            .unwrap_or(Near::Corner([view.x + (view.w - size[0]) / 2., view.y + (view.h - size[1]) / 2.]));
        let mut taken = taken(scene, self.entered_group.as_deref(), here);
        taken.extend(self.edits.awaited());
        free_slot(size, near, &taken, Some(view))
    }

    /// Where a new tile of `size` goes that belongs beside `tile`.
    pub(super) fn frame_beside(&self, tile: Frame, size: [f64; 2], window: &Window) -> Frame {
        let mut taken = self.scene.as_ref().map_or_else(Vec::new, |scene| taken(scene, self.entered_group.as_deref(), None));
        taken.extend(self.edits.awaited());
        free_slot(size, Near::Tile(tile), &taken, Some(self.board_view(window)))
    }

    /// Selects the new tile `id` and moves no further than it takes to show it, as a step that Back
    /// undoes. From where no tile can be read, it goes up to it.
    pub(super) fn show_new(&mut self, id: &str, window: &Window) {
        // The board stays under a hand that drags something on it.
        if self.drag.as_ref().is_some_and(Drag::canvas) {
            return;
        }
        let frame = self.scene.as_ref().and_then(|scene| scene.object(id)?.drawable_frame());
        let Some(frame) = frame else { return self.selection.select(id) };
        let view = self.clear_of_chrome(self.viewport(window));
        let camera = if self.camera.zoom() < super::BODY_ZOOM {
            nav_history::close_up(self.camera, frame, view, 1.)
        } else {
            nav_history::pan_to(self.camera, frame, view)
        };
        self.clear_walk();
        let moves = camera.offset != self.camera.offset || camera.zoom() != self.camera.zoom();
        let record = moves && self.availability.records_navigation();
        self.navigation.jump(&mut self.camera, &mut self.selection, camera, id, record);
        self.reconcile_group_selection();
        self.link_notice = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: Frame = Frame { x: 0., y: 0., w: 1600., h: 1000. };

    fn frame(x: f64, y: f64, w: f64, h: f64) -> Frame {
        Frame { x, y, w, h }
    }

    fn clear(slot: Frame, taken: &[Frame]) -> bool {
        taken.iter().all(|at| {
            let (dx, dy) = apart(slot, *at);
            dx >= GAP || dy >= GAP
        })
    }

    #[test]
    fn a_new_tile_goes_beside_its_anchor_in_view_first() {
        let anchor = frame(100., 100., 400., 300.);
        let beside = |taken: &[Frame], view| {
            let slot = free_slot([400., 300.], Near::Tile(anchor), taken, view);
            assert!(clear(slot, taken), "{slot:?}");
            [slot.x, slot.y]
        };
        assert_eq!(beside(&[anchor], Some(VIEW)), [524., 100.], "right of it");
        let right = frame(524., 100., 400., 300.);
        assert_eq!(beside(&[anchor, right], Some(VIEW)), [100., 424.], "below it when its right is taken");
        // Right of it is out of view, and below it is not.
        assert_eq!(beside(&[anchor], Some(frame(0., 0., 700., 900.))), [100., 424.]);
        // An anchor out of view says nothing of what the user sees.
        assert_eq!(beside(&[anchor], Some(frame(5000., 0., 700., 900.))), [524., 100.]);
        assert_eq!(beside(&[anchor], None), [524., 100.]);
    }

    #[test]
    fn a_new_tile_stays_where_it_is_wanted_if_that_is_free_and_close_to_it_otherwise() {
        let place = |taken: &[Frame]| free_slot([640., 440.], Near::Corner([480., 280.]), taken, Some(VIEW));
        assert_eq!(place(&[]), frame(480., 280., 640., 440.));
        let taken = [frame(400., 200., 300., 700.)];
        assert_eq!(place(&taken), frame(724., 280., 640., 440.));
        // With no room in view it goes beside what is there, rather than on top of it.
        let taken = [frame(0., 0., 1600., 1000.)];
        assert!(clear(place(&taken), &taken));
    }

    #[test]
    fn a_crowded_board_is_never_covered() {
        // A wall of uneven tiles, whose edges line up nowhere.
        let taken: Vec<_> = (0..900).map(|n| {
            let (column, row) = (f64::from(n % 30), f64::from(n / 30));
            frame(column * 700. + row * 3.7, row * 500. + column * 2.3, 640., 440.)
        }).collect();
        let anchor = taken[465];
        let views = [
            None,
            Some(frame(anchor.x - 100., anchor.y - 100., 1600., 1000.)),
            Some(frame(-1000., -1000., 24000., 18000.)),
        ];
        for view in views {
            for near in [Near::Tile(anchor), Near::Corner([anchor.x + 40., anchor.y + 40.])] {
                let slot = free_slot([1000., 620.], near, &taken, view);
                assert!(clear(slot, &taken), "{slot:?}");
            }
        }
    }
}
