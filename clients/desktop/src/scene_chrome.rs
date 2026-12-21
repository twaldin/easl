use super::{Viewer, pixels, xy};
use crate::palette::{GRID_DOT, REVEAL};
use easl_desktop::{Camera, Frame, Scene};
use gpui::{Bounds, Canvas, Context, Hsla, Task, Window, canvas, fill, hsla, pattern_slash, point, prelude::*, quad, rgb};
use std::time::{Duration, Instant};

fn grid_level(zoom: f64) -> (f64, f64) {
    let base = 40. * zoom;
    let mut period = base;
    while period < 16. {
        period *= 2.;
    }
    let t = if period == base { 0. } else { ((period / 2. - 8.) / 8.).clamp(0., 1.) };
    (period, t * t * (3. - 2. * t))
}

pub(super) fn dot_grid(camera: Camera) -> Canvas<()> {
    let (period, fade) = grid_level(camera.zoom());
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        let [left, top] = xy(bounds.origin);
        let scale = f64::from(window.scale_factor());
        let [x, y] = camera.offset.map(|v| v * scale);
        let period = period * scale;
        let height = f64::from(bounds.size.height) * scale;
        let mut row = y.rem_euclid(period) - period;
        let color = Hsla::from(rgb(GRID_DOT));
        let fine = color.opacity(fade as f32);
        let rows = DotRows { scale, left: left * scale, top: top * scale, right: bounds.right() };
        window.paint_layer(|window| {
            while row - scale < height {
                if row + scale > 0. {
                    rows.paint(row, x, period, color, window);
                    if fade > 0. {
                        rows.paint(row, x + period / 2., period, fine, window);
                    }
                }
                let mid = row + period / 2.;
                if fade > 0. && mid + scale > 0. && mid - scale < height {
                    rows.paint(mid, x, period / 2., fine, window);
                }
                row += period;
            }
        });
    }).absolute().inset_0()
}

struct DotRows {
    scale: f64,
    left: f64,
    top: f64,
    right: gpui::Pixels,
}

impl DotRows {
    fn paint(&self, center: f64, x: f64, period: f64, color: Hsla, window: &mut Window) {
        let from = (self.top + center - self.scale).round();
        let to = (self.top + center + self.scale).round();
        let left = (self.left + x.rem_euclid(period) - period + 0.5).round();
        let width = (1.85 * self.scale) as f32;
        let gap = ((period - f64::from(width)) + 0.5 / 255.) as f32;
        let fill_style = pattern_slash(color, width, gap);
        // Clipping the periodic fill to one device scanline makes a row of dots.
        // Keep the same horizontal phase on each scanline to stack them upright.
        let mut y = from;
        while y < to {
            let bounds = Bounds::from_corners(
                point(pixels(left / self.scale), pixels(y / self.scale)),
                point(self.right, pixels((y + 1.) / self.scale)),
            );
            window.paint_quad(fill(bounds, fill_style));
            y += 1.;
        }
    }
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
    let color = rgb(REVEAL).opacity(strength);
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        window.paint_quad(quad(bounds, pixels(4. * zoom), gpui::transparent_black(),
            pixels(pad), color, Default::default()));
    }).absolute().left(pixels(frame.x - pad)).top(pixels(frame.y - pad))
        .w(pixels(frame.w + 2. * pad)).h(pixels(frame.h + 2. * pad))
}

pub(super) fn dim(members: Vec<Frame>, zoom: f64) -> Canvas<()> {
    let pad = zoom * 12.;
    let radius = zoom * 10.;
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        let color = hsla(0., 0., 0., 0.55);
        if members.is_empty() {
            window.paint_quad(fill(bounds, color));
            return;
        }
        let scale = f64::from(window.scale_factor());
        let width = f64::from(bounds.size.width);
        let height = (f64::from(bounds.size.height) * scale).round() as u32;
        let mut current = Vec::with_capacity(members.len());
        let mut previous = Vec::with_capacity(members.len());
        let mut top = 0;
        for bottom in 0..height {
            member_cutouts(&members, pad, radius, (f64::from(bottom) + 0.5) / scale, width, scale, &mut current);
            if current == previous { continue; }
            paint_dim_band(window, bounds, color, top, bottom, scale, &previous);
            top = bottom;
            std::mem::swap(&mut current, &mut previous);
        }
        paint_dim_band(window, bounds, color, top, height, scale, &previous);
    }).absolute().inset_0()
}

// Union the cutouts on each scanline: overlapping members must stay bright at the intersection.
fn member_cutouts(members: &[Frame], pad: f64, radius: f64, y: f64, width: f64, scale: f64, spans: &mut Vec<[u32; 2]>) {
    spans.clear();
    for frame in members {
        let (top, bottom) = (frame.y - pad, frame.y + frame.h + pad);
        if y < top || y >= bottom { continue; }
        let dy = (top + radius - y).max(y - (bottom - radius)).max(0.);
        let inset = radius - (radius * radius - dy * dy).max(0.).sqrt();
        let left = frame.x - pad + inset;
        let right = frame.x + frame.w + pad - inset;
        let [left, right] = [left, right].map(|x| (x.clamp(0., width) * scale).round() as u32);
        if left < right { spans.push([left, right]); }
    }
    spans.sort_unstable();
    let mut used = 0;
    for i in 0..spans.len() {
        let span = spans[i];
        if used != 0 && spans[used - 1][1] >= span[0] {
            spans[used - 1][1] = spans[used - 1][1].max(span[1]);
        } else {
            spans[used] = span;
            used += 1;
        }
    }
    spans.truncate(used);
}

fn paint_dim_band(window: &mut Window, bounds: Bounds<gpui::Pixels>, color: gpui::Hsla, top: u32, bottom: u32, scale: f64, holes: &[[u32; 2]]) {
    if top == bottom { return; }
    let top = bounds.top() + pixels(f64::from(top) / scale);
    let bottom = bounds.top() + pixels(f64::from(bottom) / scale);
    let mut left = bounds.left();
    let mut dim = |left, right| {
        if left < right {
            window.paint_quad(fill(Bounds::from_corners(point(left, top), point(right, bottom)), color));
        }
    };
    for &[start, end] in holes {
        dim(left, bounds.left() + pixels(f64::from(start) / scale));
        left = bounds.left() + pixels(f64::from(end) / scale);
    }
    dim(left, bounds.right());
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
    fn focus_leaves_overlapping_members_bright_and_rounds_their_corners() {
        let first = Frame { x: 40., y: 40., w: 60., h: 40. };
        let second = Frame { x: 90., ..first };
        let mut holes = Vec::new();
        member_cutouts(&[first, second], 12., 10., 60., 200., 1., &mut holes);
        assert_eq!(holes, [[28, 162]]);
        member_cutouts(&[first, second], 12., 10., 28.5, 200., 1., &mut holes);
        assert_eq!(holes, [[35, 155]]);
        member_cutouts(&[first, second], 12., 10., 27.5, 200., 1., &mut holes);
        assert!(holes.is_empty());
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
