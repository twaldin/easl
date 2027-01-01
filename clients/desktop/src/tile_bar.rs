//! The tile bar: one tick per tile in reading order, which steps through the board like slides.
use super::{attention, get_around::is_tile};
use crate::palette::ACCENT;
use easl_desktop::{BoardObject, Kind, Scene};
use std::collections::HashMap;

pub(super) struct Tick<'a> {
    pub(super) id: &'a str,
    /// What the tile has to say, or none.
    pub(super) color: Option<u32>,
    /// The first tile of another section than the one before it.
    pub(super) breaks: bool,
}

/// The tiles of the board, or of the entered `group`, in the bar's order: on the whole board each
/// group's, then the rest. A tile of several groups is in the first that lists it.
pub(super) fn ticks<'a>(scene: &'a Scene, group: Option<&BoardObject>) -> Vec<Tick<'a>> {
    let mut sections: HashMap<&str, usize> = HashMap::new();
    if let Some(group) = group {
        sections.extend(group.members().iter().map(|id| (id.as_str(), 0)));
    } else {
        let mut groups: Vec<_> = scene.on_board().filter(|object| object.kind == Kind::Group && !object.archived()).collect();
        groups.sort_by(|a, b| by_place([a.frame.y, a.frame.x], &a.id, [b.frame.y, b.frame.x], &b.id));
        for (section, group) in groups.into_iter().enumerate() {
            for id in group.members() {
                sections.entry(id).or_insert(section);
            }
        }
    }
    let mut tiles: Vec<(usize, &BoardObject)> = scene.on_board().filter(|object| is_tile(object)).filter_map(|object| {
        let section = sections.get(object.id.as_str()).copied();
        Some((section.or_else(|| group.is_none().then_some(usize::MAX))?, object))
    }).collect();
    rows(&mut tiles);
    let mut before = tiles.first().map(|&(section, _)| section);
    tiles.into_iter().map(|(section, object)| Tick {
        id: &object.id,
        color: attention::reason(scene, object).map(attention::Reason::color)
            .or_else(|| (object.terminal_lifecycle() == Some("working")).then_some(ACCENT)),
        breaks: before.replace(section) != Some(section),
    }).collect()
}

fn by_place(a: [f64; 2], a_id: &str, b: [f64; 2], b_id: &str) -> std::cmp::Ordering {
    a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])).then_with(|| a_id.cmp(b_id))
}

/// Sorts into sections, and each into rows from the top, each from the left. A tile is in a row while
/// its top is within half a tile's height of the row's first one.
fn rows(tiles: &mut [(usize, &BoardObject)]) {
    tiles.sort_by(|(a_in, a), (b_in, b)| {
        a_in.cmp(b_in).then_with(|| by_place([a.frame.y, a.frame.x], &a.id, [b.frame.y, b.frame.x], &b.id))
    });
    let mut start = 0;
    for end in 1..=tiles.len() {
        let (section, first) = tiles[start];
        let ends = tiles.get(end).is_none_or(|&(next_in, next)| {
            next_in != section || next.frame.y - first.frame.y >= first.frame.h.min(next.frame.h) / 2.
        });
        if ends {
            tiles[start..end].sort_by(|(_, a), (_, b)| by_place([a.frame.x, a.frame.y], &a.id, [b.frame.x, b.frame.y], &b.id));
            start = end;
        }
    }
}

/// How far apart the ticks stand when there is room, and what a divider adds.
const PITCH: f64 = 10.;
const DIVIDER: f64 = 8.;

/// Where the ticks and the dividers stand along a strip. Painting and the pointer share it.
pub(super) struct Layout {
    pub(super) centers: Vec<f64>,
    pub(super) dividers: Vec<f64>,
    /// From one tick to the next in a section.
    pub(super) pitch: f64,
}

/// The width of a strip with room to spare, at chrome text size `scale`.
pub(super) fn strip_width(breaks: impl Iterator<Item = bool>, scale: f64) -> f64 {
    breaks.map(|breaks| if breaks { PITCH + DIVIDER } else { PITCH }).sum::<f64>() * scale
}

/// `ticks` along `width`, closer together than [`strip_width`] when it is less than that.
pub(super) fn layout(ticks: &[Tick], width: f64, scale: f64) -> Layout {
    let dividers = ticks.iter().filter(|tick| tick.breaks).count();
    let close = (width / strip_width(ticks.iter().map(|tick| tick.breaks), scale)).min(1.) * scale;
    let gap = DIVIDER * close;
    let pitch = if ticks.is_empty() { 0. } else { (PITCH * close).max(0.) };
    let mut layout = Layout { centers: Vec::with_capacity(ticks.len()), dividers: Vec::with_capacity(dividers), pitch };
    let mut x = 0.;
    for tick in ticks {
        if tick.breaks {
            layout.dividers.push(x + gap / 2.);
            x += gap;
        }
        layout.centers.push(x + pitch / 2.);
        x += pitch;
    }
    layout
}

impl Layout {
    /// The tick nearest `x`.
    pub(super) fn nearest(&self, x: f64) -> Option<usize> {
        let after = self.centers.partition_point(|&center| center < x);
        [after.checked_sub(1), Some(after).filter(|&index| index < self.centers.len())]
            .into_iter()
            .flatten()
            .min_by(|&a, &b| (self.centers[a] - x).abs().total_cmp(&(self.centers[b] - x).abs()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn scene(objects: Value) -> Scene {
        Scene::from_snapshot(serde_json::from_str(&json!({
            "board": "brd_bar", "root": "/fixture", "revision": 1, "objects": objects,
        }).to_string()).unwrap())
    }

    fn tile(id: &str, x: f64, y: f64, h: f64) -> Value {
        json!({"id": id, "type": "note", "rev": 1, "z": 0, "frame": {"x": x, "y": y, "w": 300, "h": h}, "props": {}})
    }

    fn ids<'a>(ticks: &[Tick<'a>]) -> Vec<&'a str> {
        ticks.iter().map(|tick| tick.id).collect()
    }

    fn order(tiles: Vec<Value>) -> Vec<String> {
        let scene = scene(Value::Array(tiles));
        ids(&ticks(&scene, None)).into_iter().map(str::to_owned).collect()
    }

    #[test]
    fn uneven_tops_still_read_as_rows() {
        // The right tile of the first row sits a little higher than the left one.
        assert_eq!(
            order(vec![tile("right", 400., 0., 200.), tile("below", 0., 300., 200.),
                tile("left", 0., 30., 200.), tile("belowRight", 400., 280., 200.)]),
            ["left", "right", "below", "belowRight"]
        );
    }

    #[test]
    fn short_tiles_beside_a_tall_one_keep_their_own_rows() {
        assert_eq!(
            order(vec![tile("tall", 400., 0., 1000.), tile("second", 0., 250., 200.),
                tile("first", 0., 0., 200.), tile("third", 0., 500., 200.)]),
            ["first", "tall", "second", "third"]
        );
    }

    #[test]
    fn a_staircase_is_not_one_row() {
        // Each step is within half a tile of the one before, but not of the row's first.
        assert_eq!(
            order(vec![tile("a", 800., 0., 200.), tile("b", 400., 80., 200.), tile("c", 0., 160., 200.)]),
            ["b", "a", "c"]
        );
    }

    fn group(id: &str, y: f64, members: &[&str]) -> Value {
        json!({"id": id, "type": "group", "rev": 1, "z": 0,
            "frame": {"x": 0, "y": y, "w": 900, "h": 300}, "props": {"members": members}})
    }

    fn sections(ticks: &[Tick]) -> Vec<String> {
        ticks.iter().map(|tick| format!("{}{}", if tick.breaks { "|" } else { "" }, tick.id)).collect()
    }

    #[test]
    fn groups_lead_from_the_top_and_a_tile_of_two_is_in_the_first() {
        let scene = scene(json!([
            tile("loose", 0., 0., 200.), tile("low", 0., 900., 200.), tile("shared", 400., 900., 200.),
            tile("high", 0., 1500., 200.),
            group("later", 800., &["low", "shared"]), group("earlier", 400., &["shared", "high"]),
        ]));
        assert_eq!(sections(&ticks(&scene, None)), ["shared", "high", "|low", "|loose"]);
        let later = scene.object("later").unwrap();
        assert_eq!(sections(&ticks(&scene, Some(later))), ["low", "shared"]);
    }

    #[test]
    fn a_tile_without_height_has_no_tick_and_a_flat_one_ends_its_row() {
        assert_eq!(order(vec![tile("none", 0., 0., 0.), tile("b", 400., 0., 200.), tile("a", 0., 10., 200.)]), ["a", "b"]);
        assert_eq!(order(vec![tile("b", 400., 0., 1e-300), tile("a", 0., 0., 1e-300)]), ["a", "b"]);
    }

    fn marks(breaks: &[bool]) -> Vec<Tick<'static>> {
        breaks.iter().map(|&breaks| Tick { id: "", color: None, breaks }).collect()
    }

    #[test]
    fn ticks_stand_apart_with_room_and_close_up_without() {
        let ticks = marks(&[false, false, true]);
        let roomy = layout(&ticks, 38., 1.);
        assert_eq!((roomy.centers.as_slice(), roomy.dividers.as_slice()), (&[5., 15., 33.][..], &[24.][..]));
        assert_eq!(layout(&ticks, 100., 1.).centers, roomy.centers);
        let tight = layout(&ticks, 19., 1.);
        assert_eq!((tight.centers.as_slice(), tight.dividers.as_slice(), tight.pitch), (&[2.5, 7.5, 16.5][..], &[12.][..], 5.));
    }

    #[test]
    fn the_pointer_takes_the_nearest_tick() {
        let strip = layout(&marks(&[false, false, true]), 38., 1.);
        let near = |x| strip.nearest(x);
        assert_eq!([near(-4.), near(9.), near(11.), near(23.), near(25.), near(90.)], [Some(0), Some(0), Some(1), Some(1), Some(2), Some(2)]);
        assert_eq!(layout(&[], 38., 1.).nearest(1.), None);
    }
}
