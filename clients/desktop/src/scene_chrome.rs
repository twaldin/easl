use super::{Viewer, pixels, xy};
use crate::palette::{BOARD, GRID_DOT, REVEAL};
use easl_desktop::{Camera, Frame, Scene};
use gpui::{Bounds, Canvas, Context, Corners, RenderImage, Task, Window, canvas, fill, hsla, point, prelude::*, quad, rgb};
use std::{sync::Arc, time::{Duration, Instant}};

fn grid_level(zoom: f64) -> (f64, f64) {
    let base = 40. * zoom;
    let mut period = base;
    while period < 16. {
        period *= 2.;
    }
    let t = if period == base { 0. } else { ((period / 2. - 8.) / 8.).clamp(0., 1.) };
    (period, t * t * (3. - 2. * t))
}

#[derive(Default)]
pub(super) struct Grid(Option<GridStamp>);

struct GridStamp {
    period: f64,
    fade: f64,
    scale: f32,
    columns: u32,
    image: Arc<RenderImage>,
}

impl Grid {
    pub(super) fn draw(&mut self, camera: Camera, width: f64, window: &mut Window) -> Canvas<()> {
        let (period, fade) = grid_level(camera.zoom());
        let scale = window.scale_factor();
        let wanted = (width / period).ceil() as u32 + 1;
        let cap = (1024. / (period * f64::from(scale))) as u32;
        let columns = wanted.min(cap).max(1);
        let span = period * f64::from(columns);
        if self.0.as_ref().is_none_or(|stamp| (stamp.period, stamp.fade, stamp.scale, stamp.columns) != (period, fade, scale, columns)) {
            if let Some(old) = self.0.take() {
                let _ = window.drop_image(old.image);
            }
            self.0 = Some(GridStamp { period, fade, scale, columns, image: grid_stamp(span, columns, fade, scale) });
        }
        let image = Arc::clone(&self.0.as_ref().unwrap().image);
        // One thin sprite per row, not one primitive per dot or a blended quad over the canvas.
        // Leave a quarter period before the first coarse dot so neither level straddles a stamp edge.
        let [x, y] = camera.offset;
        let x = (x - period / 4.).rem_euclid(period) - period;
        let y = y.rem_euclid(period) - period;
        canvas(|_, _, _| {}, move |bounds, (), window, _| {
            let [left, top] = xy(bounds.origin);
            let [width, height] = xy(point(bounds.size.width, bounds.size.height));
            let mut row = y;
            while row - 1. < height {
                for (midpoint, frame) in [(0., 0), (period / 2., 1)].into_iter().take(image.frame_count()) {
                    let row = row + midpoint;
                    if row + 1. <= 0. || row - 1. >= height { continue; }
                    let mut column = x;
                    while column < width {
                        let target = Bounds::from_corners(
                            point(pixels(left + column), pixels(top + row - 1.)),
                            point(pixels(left + column + span), pixels(top + row + 1.)),
                        );
                        let _ = window.paint_image(target, target, Corners::default(), Arc::clone(&image), frame, false);
                        column += span;
                    }
                }
                row += period;
            }
        }).absolute().inset_0()
    }
}

fn grid_stamp(span: f64, columns: u32, fade: f64, scale: f32) -> Arc<RenderImage> {
    let width = (span * f64::from(scale)).round() as u32;
    let height = (2. * scale).round().max(1.) as u32;
    let period = f64::from(width) / f64::from(columns);
    let background = (BOARD & 0xff) as u8;
    let contrast = f64::from((GRID_DOT & 0xff) as u8 - background);
    let stamp = |row| {
        let mut image = image::RgbaImage::from_pixel(width, height, image::Rgba([background, background, background, 255]));
        for column in 0..columns {
            for (phase, strength) in [(0.25, if row == 0 { 1. } else { fade }), (0.75, fade)] {
                if (contrast * strength).round() == 0. { continue; }
                let center = (f64::from(column) + phase) * period;
                let (left, right) = (center - f64::from(scale), center + f64::from(scale));
                for x in left.floor() as u32..(right.ceil() as u32).min(width) {
                    let amount = right.min(f64::from(x + 1)) - left.max(f64::from(x));
                    let gray = background + (contrast * strength * amount).round() as u8;
                    for y in 0..height {
                        image.put_pixel(x, y, image::Rgba([gray, gray, gray, 255]));
                    }
                }
            }
        }
        image::Frame::new(image)
    };
    Arc::new(if (contrast * fade).round() > 0. {
        RenderImage::new(vec![stamp(0), stamp(1)])
    } else {
        RenderImage::new([stamp(0)])
    })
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
