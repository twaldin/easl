//! `view.render`: a picture of part of a board for an agent, made off screen. Each HTML and video
//! tile is drawn as the window draws it, and one more page of the same browser puts the pictures
//! together with the tiles' boxes and headers. What only the window draws, such as a terminal, is a
//! box with its title there, and the reply says that it is not drawn.

use super::image_tiles::rendered;
use super::scene_chrome::grid_level;
use super::web_engine::{Engine, Fault, LONGEST, RENDERED, within};
use super::web_page::{self, Memory, Rendered};
use super::web_tiles::{body_size, source, trouble};
use super::{GROUP_HEADER, TILE_HEADER, image_body, short_line};
use crate::palette::{BOARD, GRID_DOT, HAIRLINE, HEADER, INK, MUTED, PANEL, TILE, corners, resolve};
use easl_desktop::{BoardObject, Frame, Kind, Link, Scene, board_scene, client_link::Failure, is_tile_preview};
use serde::Deserialize;
use serde_json::{Value, json};
use smol::{Executor, lock::Semaphore};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    sync::Arc,
    time::{Duration, Instant},
};

const TIMEOUT: f64 = 8_000.;
const MOST_TIMEOUT: f64 = 60_000.;
/// What the browser's start, the last pages and the picture itself may take beside that: under the
/// 30 s for which the host waits longer.
const GRACE: Duration = Duration::from_secs(28);
/// How long a page that is out of time may take to show what it has.
const LATE: Duration = Duration::from_secs(5);
const NOT_DRAWN: &str = "not drawn: Easl Desktop draws only html and video tiles off screen";

#[derive(Deserialize)]
#[serde(untagged)]
enum Target {
    One(String),
    Many(Vec<String>),
    Rect(Frame),
}

/// The params, which the host has checked.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Ask {
    target: Target,
    scale: Option<f64>,
    full: Option<bool>,
    exclude: Option<Vec<String>>,
    padding: Option<f64>,
    format: Option<String>,
    timeout_ms: Option<f64>,
}

impl Ask {
    /// It is a viewer's, for the page of a tile as an app on a Mac shows it.
    pub(super) fn is_tile_preview(&self) -> bool {
        self.exclude.as_deref().is_some_and(is_tile_preview)
    }

    /// How long the pages get.
    fn timeout(&self) -> Duration {
        Duration::from_secs_f64(self.timeout_ms.unwrap_or(TIMEOUT).clamp(0., MOST_TIMEOUT) / 1000.)
    }

    pub(super) fn limit(&self) -> Duration {
        self.timeout() + GRACE
    }

    fn ids(&self) -> &[String] {
        match &self.target {
            Target::One(id) => std::slice::from_ref(id),
            Target::Many(ids) => ids,
            Target::Rect(_) => &[],
        }
    }

    fn snapped(&self, rect: Frame) -> Frame {
        let padding = self.padding.unwrap_or(0.).max(0.);
        let [x, y] = [rect.x - padding, rect.y - padding].map(f64::floor);
        let [right, bottom] = [rect.x + rect.w + padding, rect.y + rect.h + padding].map(f64::ceil);
        Frame { x, y, w: (right - x).max(1.), h: (bottom - y).max(1.) }
    }

    /// Pixels to a point: as many as asked, or as fit in a picture of `region`.
    fn scale(&self, region: Frame) -> f64 {
        self.scale.unwrap_or(1.).min((RENDERED / (region.w * region.h)).sqrt()).min(LONGEST / region.w.max(region.h))
    }
}

/// What a request is about.
struct Plan<'a> {
    /// The objects that it names. Empty: it names a part of the board.
    targets: Vec<&'a BoardObject>,
    excluded: HashSet<&'a str>,
    /// The part of the board, before a page shows all of its content.
    outline: Frame,
}

impl<'a> Plan<'a> {
    fn new(scene: &'a Scene, ask: &Ask) -> Result<Self, Failure> {
        let ids = ask.ids();
        if let Some(gone) = ids.iter().find(|id| scene.object(id).is_none()) {
            return Err(Failure::new("not_found", format!("object {gone} is not on board {}", scene.board)));
        }
        let named = |object: &BoardObject| ids.contains(&object.id);
        let targets: Vec<_> = scene.objects.iter().filter(|object| named(object)).collect();
        let exclude = ask.exclude.as_deref().unwrap_or_default();
        let excludes = |name: &str| exclude.iter().any(|excluded| excluded == name);
        // A group takes its members with it.
        let around = |object| {
            std::iter::successors(Some(object), |object: &&BoardObject| scene.object(object.parent.as_deref()?))
                .take(scene.objects.len())
        };
        let excluded: HashSet<_> = scene.objects.iter()
            .filter(|object| !named(object) && (excludes(object.kind.as_str()) || around(*object).any(|group| excludes(&group.id))))
            .map(|object| &*object.id)
            .collect();
        // An arrow between two targets is part of what they show.
        let joins = |object: &&BoardObject| {
            let is_target = |id: &str| targets.iter().any(|target| target.id == id);
            !excluded.contains(&*object.id)
                && object.arrow().and_then(|arrow| arrow.ends()).is_some_and(|(from, to)| is_target(from) && is_target(to))
        };
        let outline = match ask.target {
            Target::Rect(rect) => rect,
            _ => union(targets.iter().copied().chain(scene.objects.iter().filter(joins)).filter_map(BoardObject::drawable_frame))
                .ok_or_else(|| Failure::new("not_found", "nothing to render: the targets have no area"))?,
        };
        let plan = Self { targets, excluded, outline };
        // Of a group, or of a part of the board, what is on it counts.
        let area = plan.targets.iter().all(|object| object.kind == Kind::Group);
        let asked: Vec<_> = plan.targets.iter().copied()
            .chain(plan.others(scene, ask.snapped(outline)).filter(|_| area))
            .filter(|object| object.kind != Kind::Group)
            .collect();
        if let Some(first) = asked.first().filter(|_| !asked.iter().any(|object| rendered(&object.kind))) {
            return Err(Failure::new("unsupported", format!(
                "Easl Desktop draws only html and video tiles off screen, and here is none ({} is of type {}): \
                 easl on a Mac draws the others",
                first.id, first.kind.as_str(),
            )));
        }
        Ok(plan)
    }

    /// What else shows in `region`.
    fn others(&self, scene: &'a Scene, region: Frame) -> impl Iterator<Item = &'a BoardObject> {
        scene.objects.iter().filter(move |object| {
            !self.excluded.contains(&*object.id) && !self.targets.iter().any(|target| target.id == object.id)
                && object.drawable_frame().is_some_and(|frame| frame.intersects(region))
        })
    }
}

fn union(frames: impl Iterator<Item = Frame>) -> Option<Frame> {
    frames.reduce(|a, b| {
        let (x, y) = (a.x.min(b.x), a.y.min(b.y));
        Frame { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
    })
}

type Pages<'a> = HashMap<&'a str, Result<Rendered, Fault>>;

/// Draws the pages of one request, each in its turn with those of the others.
struct Pager<'a> {
    engine: &'a Engine,
    link: &'a Link,
    scene: &'a Scene,
    /// Where the user left them.
    left: &'a HashMap<String, Memory>,
    turns: &'a Semaphore,
    display: f32,
    until: Instant,
}

impl<'a> Pager<'a> {
    async fn draw(&self, pages: &mut Pages<'a>, objects: impl Iterator<Item = &'a BoardObject>, scale: f64, full: bool) {
        let tasks = Executor::new();
        let drawn: Vec<_> = objects.filter(|object| rendered(&object.kind))
            .map(|object| (&*object.id, tasks.spawn(self.page(object, scale, full))))
            .collect();
        tasks.run(async {
            for (id, page) in drawn {
                pages.insert(id, page.await);
            }
        }).await;
    }

    async fn page(&self, object: &BoardObject, scale: f64, full: bool) -> Result<Rendered, Fault> {
        if let Some(problem) = object.problem() {
            return Err(Fault::Refused(problem.label().into()));
        }
        let _turn = self.turns.acquire().await;
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Fault::Slow);
        }
        let mut memory = self.left.get(&object.id).copied().unwrap_or_default();
        if full {
            memory.scroll = 0.;
        }
        let source = source(self.scene, &object.id, self.link.clone(), body_size(object));
        within(left + LATE, async {
            let lease = self.engine.lease(self.display).await?;
            web_page::render(lease, source, scale, full, memory, self.until).await
        }).await.unwrap_or(Err(Fault::Slow))
    }
}

/// Answers `ask` for `board`, whose tab may be in the background. `left` is where the user left its
/// pages, and `display` the scale of the window's display, for which the browser starts.
pub(super) async fn render(
    engine: Engine, link: Link, board: String, ask: Ask, left: HashMap<String, Memory>, turns: Arc<Semaphore>, display: f32,
) -> Result<Value, Failure> {
    let failed = |fault: Fault| Failure::unavailable(format!("cannot draw the board: {}", trouble(&fault)));
    let scene = board_scene(&link, &board).await
        .map_err(|error| Failure::unavailable(format!("cannot read board {board}: {error}")))?;
    let plan = Plan::new(&scene, &ask)?;
    // The pages' time starts once there is a browser to load them, which stays until the end.
    let lease = engine.lease(display).await.map_err(failed)?;
    let until = Instant::now() + ask.timeout();
    let pager = Pager { engine: &engine, link: &link, scene: &scene, left: &left, turns: &turns, display, until };
    let full = ask.full == Some(true);
    let mut pages = Pages::new();
    pager.draw(&mut pages, plan.targets.iter().copied(), ask.scale(ask.snapped(plan.outline)), full).await;
    let grown = union(plan.targets.iter().filter_map(|object| shown_frame(object, &pages)).chain([plan.outline])).unwrap();
    let region = ask.snapped(grown);
    let scale = ask.scale(region);
    pager.draw(&mut pages, plan.others(&scene, region), scale, false).await;

    let sheet = Sheet::new(&scene, &plan, &pages, region, scale);
    let format = ask.format.as_deref().unwrap_or("png");
    let file = {
        let _turn = turns.acquire().await;
        let format = if format == "png" { json!({"format": "png"}) } else { json!({"format": format, "quality": 90}) };
        web_page::sheet(lease, link, sheet.html, sheet.size, format).await.map_err(failed)?
    };
    Ok(json!({
        "format": format, "width": sheet.size[0], "height": sheet.size[1], "canvasRect": region, "scale": scale,
        "objects": sheet.objects, "data": file,
    }))
}

/// Where a tile shows: further down than its frame if all of its page does.
fn shown_frame(object: &BoardObject, pages: &Pages<'_>) -> Option<Frame> {
    let mut frame = object.drawable_frame()?;
    if let Some(Ok(page)) = pages.get(&*object.id) {
        frame.h = frame.h.max(page.size[1] + TILE_HEADER + 2.);
    }
    Some(frame)
}

/// The page that puts a picture together, and what is where in it.
struct Sheet {
    html: String,
    size: [f64; 2],
    objects: Vec<Value>,
}

impl Sheet {
    fn new(scene: &Scene, plan: &Plan<'_>, pages: &Pages<'_>, region: Frame, scale: f64) -> Self {
        let size = [region.w, region.h].map(|side| (side * scale).round().max(1.));
        let mut sheet = Self { html: style(region, scale), size, objects: Vec::new() };
        for object in &scene.objects {
            let target = plan.targets.iter().any(|target| target.id == object.id);
            let Some(frame) = shown_frame(object, pages)
                .filter(|frame| target || !plan.excluded.contains(&*object.id) && frame.intersects(region)) else { continue };
            sheet.add(scene, object, frame, pages.get(&*object.id), region, scale);
        }
        sheet.html.push_str("</div>");
        sheet
    }

    fn add(
        &mut self, scene: &Scene, object: &BoardObject, frame: Frame, page: Option<&Result<Rendered, Fault>>,
        region: Frame, scale: f64,
    ) {
        let group = object.kind == Kind::Group;
        let (state, reason) = match page {
            Some(Ok(page)) if page.unsettled => ("placeholder", Some("the page did not finish in time".to_owned())),
            Some(Ok(page)) => match &page.problem {
                Some(problem) => ("failed", Some(problem.to_string())),
                None => ("rendered", None),
            },
            Some(Err(Fault::Slow)) => ("placeholder", Some("timed out".into())),
            Some(Err(fault)) => ("failed", Some(trouble(fault).to_string())),
            None if group => ("rendered", None),
            None => ("placeholder", Some(NOT_DRAWN.into())),
        };
        let edge = |at: f64, side: usize, round: fn(f64) -> f64| round(at * scale).clamp(0., self.size[side]);
        let [x, y] = [edge(frame.x - region.x, 0, f64::floor), edge(frame.y - region.y, 1, f64::floor)];
        let [right, bottom] = [
            edge(frame.x + frame.w - region.x, 0, f64::ceil), edge(frame.y + frame.h - region.y, 1, f64::ceil),
        ];
        let mut said = json!({
            "id": object.id, "type": object.kind.as_str(), "state": state,
            "pixelRect": {"x": x, "y": y, "w": right - x, "h": bottom - y},
        });
        if let Some(Ok(page)) = page {
            let [w, h] = page.content;
            said["contentSize"] = json!({"w": w, "h": h});
            let body = body_size(object);
            let [x, y] = [0, 1].map(|side| (page.content[side] - body[side]).round().max(0.));
            if x > 0. || y > 0. {
                said["overflow"] = json!({"x": x, "y": y});
            }
        }
        // A drawing has no box to stand for it: it would cover what is under it.
        if !matches!(object.kind, Kind::Shape | Kind::Arrow) {
            let author = object.author_name(scene).map(|name| format!("<small>by {}</small>", escaped(&short_line(name))));
            let _ = write!(
                self.html, "<div class=\"{}\" style=\"left:{}px;top:{}px;width:{}px;height:{}px\"><header><b>{}</b>{}</header>",
                if group { "group" } else { "tile" }, frame.x - region.x, frame.y - region.y, frame.w, frame.h,
                escaped(&short_line(object.title())), author.unwrap_or_default(),
            );
            match page {
                Some(Ok(Rendered { png, size: [w, h], .. })) => {
                    let _ = write!(
                        self.html, "<img decoding=\"sync\" style=\"width:{w}px;height:{h}px\" src=\"data:image/png;base64,{png}\">",
                    );
                }
                _ if group => {}
                _ => {
                    let room = image_body(frame, 1.);
                    let label = page.and(reason.as_deref()).map_or_else(|| "Not drawn".into(), escaped);
                    let _ = write!(self.html, "<p style=\"height:{}px\">{label}</p>", room.h.max(0.));
                }
            }
            self.html.push_str("</div>");
        }
        if let Some(reason) = reason {
            said["reason"] = reason.into();
        }
        self.objects.push(said);
    }
}

/// The start of a picture's page: its colors, sizes and grid are the window's.
fn style(region: Frame, scale: f64) -> String {
    let color = |slot: u32| format!("#{:06x}", resolve(slot));
    let (period, _) = grid_level(scale);
    let [left, top] = [region.x, region.y].map(|at| (-at * scale).rem_euclid(period) - period / 2.);
    format!(
        "<style>\
         html{{overflow:hidden;background:{board} radial-gradient(circle,{dot} 1px,transparent 1.5px) {left}px {top}px/{period}px {period}px}}\
         body{{margin:0;padding:0}}\
         .board{{position:absolute;left:0;top:0;width:{w}px;height:{h}px;transform:scale({scale});transform-origin:0 0;color:{ink}}}\
         .board>div{{position:absolute;box-sizing:border-box;overflow:hidden}}\
         .tile{{border:1px solid {line};border-radius:{corner}px;background:{tile}}}\
         .group{{border:1px solid {line};border-radius:calc({corner}px*1.25);background:{panel}}}\
         header{{display:flex;align-items:center;gap:8px;white-space:nowrap}}\
         .tile>header{{height:{TILE_HEADER}px;padding:0 8px;background:{header};font-size:13px}}\
         .group>header{{height:{GROUP_HEADER}px;padding:0 14px;font-size:15px}}\
         b,small{{overflow:hidden;text-overflow:ellipsis}}\
         .tile b{{font-weight:500}}.group b{{font-weight:600}}\
         small{{margin-left:auto;flex:none;max-width:35%;color:{muted};font-size:11px}}\
         img{{display:block;max-width:none}}\
         p{{box-sizing:border-box;margin:0;padding:8px;overflow:hidden;color:{muted};font-size:12px}}\
         </style><div class=\"board\">",
        board = color(BOARD), dot = color(GRID_DOT), w = region.w, h = region.h, ink = color(INK), line = color(HAIRLINE),
        tile = color(TILE), corner = corners(), panel = color(PANEL), header = color(HEADER), muted = color(MUTED),
    )
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(id: &str, kind: &str, [x, y, w, h]: [f64; 4], props: Value) -> Value {
        json!({"id": id, "type": kind, "rev": 1, "z": 0, "frame": {"x": x, "y": y, "w": w, "h": h}, "props": props})
    }

    fn scene(objects: Value) -> Scene {
        Scene::from_snapshot(serde_json::from_str(&json!({
            "board": "brd_a", "root": "/repo", "revision": 1, "opening": "o1", "objects": objects,
        }).to_string()).unwrap())
    }

    fn ask(params: Value) -> Ask {
        serde_json::from_value(params).unwrap()
    }

    fn page(size: [f64; 2], content: [f64; 2]) -> Result<Rendered, Fault> {
        Ok(Rendered { png: "cGl4ZWxz".into(), size, content, unsettled: false, problem: None })
    }

    #[test]
    fn a_reply_places_each_object_and_owns_up_to_what_is_not_drawn() {
        let scene = scene(json!([
            tile("obj_page", "html", [10.5, 20., 100., 78.], json!({"html": "x", "title": "<b>&"})),
            tile("obj_shell", "terminal", [200., 20., 50., 60.], json!({"title": "Shell"})),
            tile("obj_far", "note", [900., 0., 50., 60.], json!({"markdown": "x"})),
            tile("obj_late", "html", [120., 20., 40., 60.], json!({"html": "x"})),
        ]));
        let ask = ask(json!({"target": {"x": 10, "y": 20, "w": 240, "h": 78}, "scale": 2}));
        let plan = Plan::new(&scene, &ask).unwrap();
        let region = ask.snapped(plan.outline);
        let pages = Pages::from([("obj_page", page([98., 50.], [98., 130.4])), ("obj_late", Err(Fault::Slow))]);
        let sheet = Sheet::new(&scene, &plan, &pages, region, ask.scale(region));
        assert_eq!(sheet.size, [480., 156.]);
        let find = |id: &str| sheet.objects.iter().find(|object| object["id"] == id);
        assert_eq!(find("obj_page").unwrap(), &json!({
            "id": "obj_page", "type": "html", "state": "rendered", "pixelRect": {"x": 1., "y": 0., "w": 200., "h": 156.},
            "contentSize": {"w": 98., "h": 130.4}, "overflow": {"x": 0., "y": 80.},
        }));
        for (id, reason) in [("obj_shell", NOT_DRAWN), ("obj_late", "timed out")] {
            let object = find(id).unwrap();
            assert_eq!((&object["state"], &object["reason"]), (&json!("placeholder"), &json!(reason)), "{id}");
        }
        assert!(find("obj_far").is_none());
        assert!(sheet.html.contains("<b>&lt;b>&amp;</b>"), "a title is markup in the picture");
    }

    #[test]
    fn a_whole_page_makes_its_tile_and_the_picture_longer() {
        let scene = scene(json!([tile("obj_page", "html", [0., 0., 100., 78.], json!({"html": "x"}))]));
        let ask = ask(json!({"target": "obj_page", "full": true, "padding": 4}));
        let plan = Plan::new(&scene, &ask).unwrap();
        let pages = Pages::from([("obj_page", page([98., 500.], [98., 500.]))]);
        assert_eq!(shown_frame(plan.targets[0], &pages).unwrap().h, 528.);
        let region = ask.snapped(shown_frame(plan.targets[0], &pages).unwrap());
        assert_eq!(region, Frame { x: -4., y: -4., w: 108., h: 536. });
        // No side is longer than the browser draws, and the picture has its limit too.
        let scale = |w: f64, h: f64| ask.scale(Frame { x: 0., y: 0., w, h });
        assert_eq!(scale(100., 32_768.), 0.5);
        assert_eq!(scale(16_000., 8_000.), 0.5);
    }

    #[test]
    fn a_request_with_nothing_to_draw_is_refused_and_a_group_takes_its_members_along() {
        let mut objects = json!([
            tile("obj_page", "html", [0., 40., 100., 60.], json!({"html": "x"})),
            tile("obj_shell", "terminal", [0., 100., 100., 60.], json!({})),
            tile("obj_group", "group", [0., 0., 200., 200.], json!({"title": "Cards"})),
        ]);
        objects[0]["parent"] = "obj_group".into();
        let scene = scene(objects);
        let plan = |params: Value| Plan::new(&scene, &ask(params)).map(|plan| plan.excluded.len()).map_err(|failure| failure.code);
        assert_eq!(plan(json!({"target": "obj_shell"})), Err("unsupported"));
        assert_eq!(plan(json!({"target": "obj_gone"})), Err("not_found"));
        assert_eq!(plan(json!({"target": ["obj_shell", "obj_page"]})), Ok(0));
        assert_eq!(plan(json!({"target": "obj_group"})), Ok(0), "a page is on it");
        let rect = json!({"x": 0, "y": 0, "w": 200, "h": 200});
        assert_eq!(plan(json!({"target": rect, "exclude": ["obj_group"]})), Err("unsupported"), "only the terminal is left");
        assert_eq!(plan(json!({"target": rect, "exclude": ["obj_group", "terminal"]})), Ok(3), "an empty board is drawn as one");
        assert_eq!(plan(json!({"target": "obj_page", "exclude": ["html", "obj_group"]})), Ok(1), "a target is always drawn");
    }
}
