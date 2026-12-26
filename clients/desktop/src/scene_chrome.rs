use super::{Viewer, pixels, xy};
use crate::palette::{BOARD, GRID_DOT, REVEAL, rgb};
use easl_desktop::{Camera, Frame, Scene};
use gpui::{Bounds, Canvas, Context, Hsla, Pixels, Task, Window, canvas, dot_lattice, fill, hsla, point, prelude::*, quad};
use std::ops::Range;
use std::time::{Duration, Instant};

pub(super) fn grid_level(zoom: f64) -> (f64, f64) {
    let base = 40. * zoom;
    let mut period = base;
    while period < 16. {
        period *= 2.;
    }
    let t = if period == base { 0. } else { ((period / 2. - 8.) / 8.).clamp(0., 1.) };
    (period, t * t * (3. - 2. * t))
}

pub(super) fn dot_grid(camera: Camera) -> Canvas<()> {
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        let [left, top] = xy(bounds.origin);
        let scale = f64::from(window.scale_factor());
        // A picture can have fewer pixels than points, where the dots would run together.
        let coarse = scale.min(1.);
        let (period, fade) = grid_level(camera.zoom() * coarse);
        let period = period * scale / coarse;
        let origin = [left + camera.offset[0], top + camera.offset[1]]
            .map(|at| (at * scale).rem_euclid(period) as f32);
        window.paint_quad(fill(bounds, dot_lattice(rgb(BOARD), rgb(GRID_DOT), period as f32, origin, fade as f32)));
    }).absolute().inset_0()
}

pub(super) struct Reveal {
    link: u64,
    board: String,
    epoch: u64,
    opening: Option<String>,
    pub(super) id: String,
    started: Instant,
    tick: Option<Task<()>>,
}

impl Reveal {
    pub(super) fn new(link: u64, scene: &Scene, id: &str) -> Self {
        Self { link, board: scene.board.clone(), epoch: scene.epoch, opening: scene.opening.clone(), id: id.into(), started: Instant::now(), tick: None }
    }

    pub(super) fn strength(&self, link: u64, scene: &Scene, selected: Option<&str>, now: Instant) -> f32 {
        if self.link != link || self.board != scene.board || self.epoch != scene.epoch
            || self.opening != scene.opening || selected != Some(self.id.as_str())
        {
            return 0.;
        }
        reveal_strength(now.duration_since(self.started).as_secs_f32())
    }

    pub(super) fn schedule(&mut self, cx: &mut Context<Viewer>) {
        if self.tick.is_some() {
            return;
        }
        let elapsed = self.started.elapsed();
        let hold = Duration::from_millis(800).saturating_sub(elapsed);
        let left = Duration::from_millis(2800).saturating_sub(elapsed);
        let delay = hold.max(Duration::from_millis(33)).min(left);
        self.tick = Some(cx.spawn(async move |viewer, cx| {
            cx.background_executor().timer(delay).await;
            let _ = viewer.update(cx, |viewer, cx| {
                if let Some(reveal) = &mut viewer.reveal {
                    reveal.tick = None;
                    cx.notify();
                }
            });
        }));
    }
}

fn reveal_strength(seconds: f32) -> f32 {
    let fade = ((seconds - 0.8) / 2.).clamp(0., 1.);
    1. - fade * fade
}

pub(super) fn flash(frame: Frame, zoom: f64, strength: f32) -> Canvas<()> {
    let pad = (3. * zoom).max(1.);
    let color = rgb(REVEAL);
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        window.paint_quad(quad(bounds, pixels(4. * zoom), color.opacity(0.3 * strength),
            pixels(pad), color.opacity(strength), Default::default()));
    }).absolute().left(pixels(frame.x - pad)).top(pixels(frame.y - pad))
        .w(pixels(frame.w + 2. * pad)).h(pixels(frame.h + 2. * pad))
}

pub(super) fn dim(frame: Frame, zoom: f64) -> Canvas<()> {
    let pad = zoom * 12.;
    let radius = zoom * 10.;
    let hole = Frame {
        x: frame.x - pad, y: frame.y - pad, w: frame.w + 2. * pad, h: frame.h + 2. * pad,
    };
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        let color = hsla(0., 0., 0., 0.55);
        let scale = f64::from(window.scale_factor());
        let width = f64::from(bounds.size.width);
        let height = (f64::from(bounds.size.height) * scale).round() as u32;
        let mut previous = None;
        let mut top = 0;
        for bottom in 0..height {
            let span = cutout(hole, radius, (f64::from(bottom) + 0.5) / scale, width, scale);
            if span != previous {
                paint_dim_band(window, bounds, color, top..bottom, scale, previous);
                top = bottom;
                previous = span;
            }
        }
        paint_dim_band(window, bounds, color, top..height, scale, previous);
    }).absolute().inset_0()
}

fn cutout(hole: Frame, radius: f64, y: f64, width: f64, scale: f64) -> Option<[u32; 2]> {
    let bottom = hole.y + hole.h;
    if y < hole.y || y >= bottom {
        return None;
    }
    let dy = (hole.y + radius - y).max(y - (bottom - radius)).max(0.);
    let inset = radius - (radius * radius - dy * dy).sqrt();
    let [left, right] = [hole.x + inset, hole.x + hole.w - inset]
        .map(|x| (x.clamp(0., width) * scale).round() as u32);
    (left < right).then_some([left, right])
}

fn paint_dim_band(
    window: &mut Window, bounds: Bounds<Pixels>, color: Hsla, rows: Range<u32>, scale: f64, hole: Option<[u32; 2]>,
) {
    if rows.is_empty() { return; }
    let at = |v| pixels(f64::from(v) / scale);
    let top = bounds.top() + at(rows.start);
    let bottom = bounds.top() + at(rows.end);
    let mut dim = |left, right| {
        if left < right {
            window.paint_quad(fill(Bounds::from_corners(point(left, top), point(right, bottom)), color));
        }
    };
    if let Some([start, end]) = hole {
        dim(bounds.left(), bounds.left() + at(start));
        dim(bounds.left() + at(end), bounds.right());
    } else {
        dim(bounds.left(), bounds.right());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_midpoints_join_the_coarse_lattice_without_popping() {
        assert_eq!(grid_level(0.1), (16., 0.));
        assert_eq!(grid_level(0.25), (20., 0.15625));
        let (before, fade) = grid_level(0.4 - 1e-6);
        let (after, _) = grid_level(0.4);
        assert!((before / 2. - after).abs() < 0.001);
        assert!(fade > 0.99999);
    }

    #[test]
    fn focus_leaves_a_single_rounded_frame_bright_and_clips_to_the_viewport() {
        let hole = Frame { x: 28., y: 28., w: 134., h: 64. };
        assert_eq!(cutout(hole, 10., 60., 200., 1.), Some([28, 162]));
        assert_eq!(cutout(hole, 10., 28.5, 200., 1.), Some([35, 155]));
        assert_eq!(cutout(hole, 10., 27.5, 200., 1.), None);
        assert_eq!(cutout(Frame { x: -10., ..hole }, 10., 60., 100., 2.), Some([0, 200]));
        assert_eq!(cutout(Frame { x: 201., ..hole }, 10., 60., 200., 1.), None);
    }

    #[test]
    fn reveal_holds_then_reaches_zero() {
        assert_eq!(reveal_strength(0.8), 1.);
        assert!((reveal_strength(1.8) - 0.75).abs() < 0.001);
        assert_eq!(reveal_strength(2.8), 0.);
        assert_eq!(reveal_strength(5.), 0.);
    }

    #[test]
    fn reveal_does_not_cross_a_board_opening_even_if_the_target_id_matches() {
        let snapshot = |board, opening| {
            Scene::from_snapshot(serde_json::from_str(&serde_json::json!({
                "board": board, "opening": opening, "root": "/fixture", "revision": 1,
                "objects": [],
            }).to_string()).unwrap())
        };
        let original = snapshot("brd_a", "first");
        let reopened = snapshot("brd_a", "second");
        let another = snapshot("brd_b", "first");
        let reveal = Reveal::new(1, &original, "obj_found");
        let now = reveal.started;
        assert_eq!(reveal.strength(1, &original, Some("obj_found"), now), 1.);
        assert_eq!(reveal.strength(1, &reopened, Some("obj_found"), now), 0.);
        assert_eq!(reveal.strength(1, &another, Some("obj_found"), now), 0.);
    }
}
