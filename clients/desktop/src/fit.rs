//! What a view of the whole board aims at: its work, and not the strays far from it.

use super::{Viewer, pixels, style};
use crate::palette::{ACCENT, HIGHLIGHT, MUTED, rgb};
use easl_desktop::{BoardObject, Camera, Frame, Kind, Scene};
use gpui::{Context, Div, FontWeight, MouseButton, MouseDownEvent, div, prelude::*, px};

/// Frames at most so far apart, edge to edge, are one cluster of work.
const APART: f64 = 1500.;
/// The zoom under which a cluster is too small to read as a whole.
const READABLE: f64 = 0.5;
/// The zoom that a board with more than that opens at.
const WORKING: f64 = 0.75;
/// The space around what a view aims at, in screen pixels, as [`Camera::fit`] leaves it.
const MARGIN: f64 = 24.;

/// What a view shows that the user has not moved since, so that a window of another size shows it too.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Shows {
    /// Where the board opened.
    Work,
    /// The main cluster, or all of the board if that is not too small to see.
    Main,
    All,
}

impl Shows {
    /// Moves `camera` there. False: the board is empty.
    pub(super) fn aim(self, camera: &mut Camera, scene: &Scene, viewport: Frame) -> bool {
        let objects = pieces(scene);
        let Some(all) = bounds(&objects) else { return false };
        match self {
            Self::All => camera.fit(all, viewport),
            Self::Main => {
                camera.fit(all, viewport);
                if camera.zoom() < Camera::ZOOM_PRESETS[0]
                    && let Some(main) = bounds(&cluster(&objects, None))
                {
                    camera.fit(main, viewport);
                }
            }
            Self::Work => open(camera, &objects, viewport),
        }
        true
    }
}

impl Viewer {
    /// The one thing to do where the board shows none of its objects: go back to them.
    pub(super) fn way_back(&self, viewport: Frame, footer: f64, cx: &Context<Self>) -> Option<Div> {
        let objects = &self.scene.as_ref()?.objects;
        let shown = |object: &BoardObject| {
            object.drawable_frame().is_some_and(|frame| self.camera.screen_frame(frame).intersects(viewport))
        };
        if self.hide_board_chrome || objects.is_empty() || objects.iter().any(shown) {
            return None;
        }
        let chrome = self.chrome_text();
        let pill = style::floating(div()).id("way-back").h(chrome.px(30.)).px_4().rounded_full()
            .flex().items_center().gap_1().text_size(chrome.px(12.)).cursor_pointer()
            .hover(|pill| pill.bg(rgb(HIGHLIGHT))).active(|pill| pill.opacity(0.7))
            .child(div().text_color(rgb(MUTED)).child("Nothing here ·"))
            .child(div().text_color(rgb(ACCENT)).font_weight(FontWeight::SEMIBOLD).child("Back to content"))
            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                viewer.fit_board(viewport);
                cx.notify();
            }));
        Some(div().absolute().left(pixels(viewport.x)).w(pixels(viewport.w))
            .bottom(pixels(footer + self.composer_insets(None, viewport)[1]) + px(12.)).flex().justify_center().child(pill))
    }
}

type Piece<'a> = (&'a BoardObject, Frame);

/// What makes up the board's clusters. An arrow does not: one between two of them would join them.
fn pieces(scene: &Scene) -> Vec<Piece<'_>> {
    let pieces = |arrows: bool| -> Vec<_> {
        scene.objects.iter()
            .filter(|object| (object.kind == Kind::Arrow) == arrows)
            .filter_map(|object| Some((object, object.drawable_frame()?)))
            .collect()
    };
    let tiles = pieces(false);
    if tiles.is_empty() { pieces(true) } else { tiles }
}

fn bounds(pieces: &[Piece<'_>]) -> Option<Frame> {
    pieces.iter().map(|(_, frame)| *frame).reduce(|all, frame| {
        let (x, y) = (all.x.min(frame.x), all.y.min(frame.y));
        let (right, bottom) = ((all.x + all.w).max(frame.x + frame.w), (all.y + all.h).max(frame.y + frame.h));
        Frame { x, y, w: right - x, h: bottom - y }
    })
}

/// Which cluster each frame is in: frames at most [`APART`] from each other are in one, and so is
/// what joins them.
fn clusters(frames: &[Frame]) -> Vec<usize> {
    fn root(parents: &mut [usize], mut at: usize) -> usize {
        while parents[at] != at {
            parents[at] = parents[parents[at]];
            at = parents[at];
        }
        at
    }
    let mut parents: Vec<_> = (0..frames.len()).collect();
    let mut order = parents.clone();
    order.sort_unstable_by(|&a, &b| frames[a].x.total_cmp(&frames[b].x));
    for (n, &at) in order.iter().enumerate() {
        let frame = frames[at];
        for &other in &order[n + 1..] {
            let next = frames[other];
            if next.x > frame.x + frame.w + APART {
                break;
            }
            if next.y <= frame.y + frame.h + APART && frame.y <= next.y + next.h + APART {
                let (a, b) = (root(&mut parents, at), root(&mut parents, other));
                parents[b] = a;
            }
        }
    }
    (0..frames.len()).map(|at| root(&mut parents, at)).collect()
}

/// The pieces of the cluster that `with` is in, or else of the main one: the one with the most
/// objects, or of those the one that covers the most.
fn cluster<'a>(pieces: &[Piece<'a>], with: Option<usize>) -> Vec<Piece<'a>> {
    let frames: Vec<_> = pieces.iter().map(|(_, frame)| *frame).collect();
    let clusters = clusters(&frames);
    let main = with.map(|at| clusters[at]).or_else(|| {
        let mut sizes = vec![(0_usize, 0_f64); frames.len()];
        for (cluster, frame) in clusters.iter().zip(&frames) {
            sizes[*cluster].0 += 1;
            sizes[*cluster].1 += frame.w * frame.h;
        }
        (0..sizes.len()).max_by(|&a, &b| sizes[a].0.cmp(&sizes[b].0).then(sizes[a].1.total_cmp(&sizes[b].1)))
    });
    pieces.iter().zip(clusters).filter(|(_, cluster)| Some(*cluster) == main).map(|(piece, _)| *piece).collect()
}

/// Opens where the work is, at a size to read: the cluster with the agent that did something last,
/// or else the main one, whole if that can be read, or else around that agent or the tile that
/// changed last.
fn open(camera: &mut Camera, pieces: &[Piece<'_>], viewport: Frame) {
    let agent = (0..pieces.len())
        .filter(|&at| pieces[at].0.terminal_lifecycle().is_some())
        .max_by_key(|&at| pieces[at].0.updated);
    let cluster = cluster(pieces, agent);
    let Some(work) = bounds(&cluster) else { return };
    camera.fit(work, viewport);
    if camera.zoom() >= READABLE {
        return;
    }
    let aim = agent.map(|at| pieces[at]).or_else(|| {
        // The first in reading order, where no tile says when it changed.
        cluster.iter().filter(|(object, _)| object.kind != Kind::Group).copied().min_by(|(a, at), (b, other)| {
            b.updated.cmp(&a.updated).then(at.y.total_cmp(&other.y)).then(at.x.total_cmp(&other.x))
        })
    });
    let aim = aim.map_or(work, |(_, frame)| frame);
    camera.zoom_to(WORKING, [0., 0.]);
    let zoom = camera.zoom();
    // Along each axis: the tile in the middle, or its start if it is longer than the view, and no
    // more of the empty board beside the work than the margin.
    let axis = |[from, length]: [f64; 2], [tile, side]: [f64; 2], [start, extent]: [f64; 2]| {
        let (from, room) = (from + MARGIN, length - 2. * MARGIN);
        if extent * zoom <= room {
            return from + (room - extent * zoom) / 2. - start * zoom;
        }
        let place = from - tile * zoom + ((room - side * zoom) / 2.).max(0.);
        place.clamp(from + room - (start + extent) * zoom, from - start * zoom)
    };
    camera.offset = [
        axis([viewport.x, viewport.w], [aim.x, aim.w], [work.x, work.w]),
        axis([viewport.y, viewport.h], [aim.y, aim.h], [work.y, work.h]),
    ];
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const VIEW: Frame = Frame { x: 0., y: 46., w: 1600., h: 900. };

    fn scene(objects: Vec<Value>) -> Scene {
        let objects: Vec<_> = objects.into_iter().enumerate().map(|(n, mut object)| {
            object["id"] = format!("obj_{n}").into();
            object["rev"] = 1.into();
            object["z"] = n.into();
            object
        }).collect();
        let board = json!({"board": "brd_fit", "root": "/fit", "revision": 1, "objects": objects});
        Scene::from_snapshot(serde_json::from_str(&board.to_string()).unwrap())
    }

    fn tile(kind: &str, [x, y, w, h]: [f64; 4]) -> Value {
        json!({"type": kind, "frame": {"x": x, "y": y, "w": w, "h": h}, "props": {}})
    }

    /// `rows` rows of ten notes, from the board's origin.
    fn notes(rows: usize) -> Vec<Value> {
        (0..rows * 10).map(|n| tile("note", [(n % 10) as f64 * 900., (n / 10) as f64 * 600., 800., 500.])).collect()
    }

    fn agent(frame: [f64; 4], at: &str) -> Value {
        let mut agent = tile("terminal", frame);
        agent["props"] = json!({"agent": {"kind": "omp"}, "lifecycle": {"state": "working"}});
        agent["updatedAt"] = at.into();
        agent
    }

    fn view(shows: Shows, scene: &Scene) -> Camera {
        let mut camera = Camera::default();
        assert!(shows.aim(&mut camera, scene, VIEW));
        camera
    }

    /// Whether all of `frame` is in view, with room around it.
    fn holds(camera: &Camera, [x, y, w, h]: [f64; 4]) -> bool {
        let shown = camera.screen_frame(Frame { x, y, w, h });
        let room = MARGIN - 1e-6;
        shown.x >= VIEW.x + room && shown.y >= VIEW.y + room
            && shown.x + shown.w <= VIEW.x + VIEW.w - room && shown.y + shown.h <= VIEW.y + VIEW.h - room
    }

    const NOTES: [f64; 4] = [0., 0., 8900., 2900.];

    #[test]
    fn a_fit_leaves_strays_out_that_would_make_the_board_too_small_and_the_next_shows_them() {
        let mut objects = notes(5);
        objects.push(tile("note", [40_000., 45_000., 800., 500.]));
        let mut arrow = tile("arrow", [4000., 2000., 36_000., 43_000.]);
        arrow["props"] = json!({"points": [[4000., 2000.], [40_000., 45_000.]]});
        objects.push(arrow);
        let board = scene(objects);
        let main = view(Shows::Main, &board);
        assert!(holds(&main, NOTES) && main.zoom() > 0.17, "{main:?}");
        let all = view(Shows::All, &board);
        assert!(holds(&all, NOTES) && holds(&all, [40_000., 45_000., 800., 500.]), "{all:?}");
    }

    #[test]
    fn a_fit_shows_everything_that_can_still_be_seen() {
        let mut objects = notes(1);
        objects.push(tile("note", [12_000., 0., 800., 500.]));
        let main = view(Shows::Main, &scene(objects));
        assert!(holds(&main, [0., 0., 12_800., 500.]), "{main:?}");
    }

    #[test]
    fn a_new_board_opens_whole_if_it_can_be_read() {
        let camera = view(Shows::Work, &scene(notes(1)[..2].to_vec()));
        assert!(holds(&camera, [0., 0., 1700., 500.]), "{camera:?}");
        assert!(camera.zoom() > 0.9);
    }

    #[test]
    fn a_new_board_opens_at_the_agent_that_did_something_last() {
        let (old, new) = ([4500., 3000., 760., 520.], [30_000., 0., 760., 520.]);
        let mut objects = notes(5);
        objects.extend([agent(old, "2026-01-02T10:00:00Z"), agent(new, "2026-01-02T11:00:00Z")]);
        // It has a small cluster to itself, away from the notes.
        let camera = view(Shows::Work, &scene(objects.clone()));
        assert!(holds(&camera, new) && camera.zoom() == 1., "{camera:?}");
        objects[50]["updatedAt"] = "2026-01-02T12:00:00Z".into();
        let camera = view(Shows::Work, &scene(objects));
        assert!(holds(&camera, old) && camera.zoom() == WORKING, "{camera:?}");
    }

    #[test]
    fn a_new_board_without_agents_opens_at_its_last_change_and_shows_no_more_empty_board_than_it_must() {
        let mut objects = notes(5);
        objects.push(tile("note", [-40_000., 0., 800., 500.]));
        let first = view(Shows::Work, &scene(objects.clone()));
        assert!(holds(&first, [0., 0., 800., 500.]), "{first:?}");
        assert_eq!(first.screen_frame(Frame { x: 0., y: 0., w: 1., h: 1. }).x, VIEW.x + MARGIN);
        objects[49]["updatedAt"] = "2026-01-02T12:00:00Z".into();
        let last = view(Shows::Work, &scene(objects));
        assert!(holds(&last, [8100., 2400., 800., 500.]), "{last:?}");
    }

    #[test]
    fn an_empty_board_has_nothing_to_aim_at() {
        assert!(!Shows::Main.aim(&mut Camera::default(), &scene(Vec::new()), VIEW));
    }
}
