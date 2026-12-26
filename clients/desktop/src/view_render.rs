//! `view.render`, and the same picture for the clipboard and for a file: part of a board, made where
//! no window shows it. A viewer off screen draws it with the code that draws the user's window. What
//! that viewer does not read for itself is fetched here first: a page from the browser, a browser
//! tile from the machine that draws it, and a terminal's screen from its session in the window.

use super::board_picture::{Drawn, Lent, Order, Painter, State, Told, View};
use super::image_tiles::rendered;
use super::terminal_view::LentScreen;
use super::web_engine::{self, Engine, Fault, LONGEST, RENDERED, TALLEST, within};
use super::web_page::{self, Memory, Rendered};
use super::web_tiles::{body_size, source, trouble};
use super::{TILE_HEADER, chip_bounds, drawing};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use easl_desktop::{
    BoardObject, Frame, Kind, Link, Scene, api_call, board_scene, client_link::Failure, is_tile_preview,
};
use gpui::RenderImage;
use image::{RgbaImage, codecs::{jpeg::JpegEncoder, png::PngEncoder}};
use serde::Deserialize;
use serde_json::{Value, json};
use smol::{Executor, channel::{self, Sender}, lock::Semaphore};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

const TIMEOUT: f64 = 8_000.;
const MOST_TIMEOUT: f64 = 60_000.;
/// What the browser's start, the last tiles and the picture itself may take beside that: under the
/// 30 s for which the host waits longer.
const GRACE: Duration = Duration::from_secs(28);
/// Why a tile is not drawn that had no time left.
pub(super) const TIMED_OUT: &str = "timed out";
/// How long a tile that is out of time may take to show what it has.
const LATE: Duration = Duration::from_secs(5);
/// How long the viewer off screen has at least, whatever the browser took.
const READ: Duration = Duration::from_secs(4);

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
    /// How long the tiles get.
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
}

/// What a picture is of.
pub(super) struct Plan {
    /// The objects that it names. Empty: it names a part of the board.
    targets: HashSet<String>,
    excluded: HashSet<String>,
    /// The part of the board, before a tile shows all of its content.
    outline: Frame,
    padding: f64,
    scale: f64,
    pub(super) full: bool,
    /// Without the dots of the board and the names of the authors.
    plain: bool,
}

impl Plan {
    fn new(scene: &Scene, ask: &Ask) -> Result<Self, Failure> {
        let ids = ask.ids();
        if let Some(gone) = ids.iter().find(|id| scene.object(id).is_none()) {
            return Err(Failure::new("not_found", format!("object {gone} is not on board {}", scene.board)));
        }
        let targets: HashSet<_> = ids.iter().cloned().collect();
        let exclude = ask.exclude.as_deref().unwrap_or_default();
        // It could be this app's own, which would then show a small picture of the page.
        if is_tile_preview(exclude) && ids.iter().any(|id| scene.object(id).is_some_and(|object| object.kind != Kind::Browser)) {
            return Err(Failure::new("unsupported", "each Easl Desktop draws its pages itself"));
        }
        let excludes = |name: &str| exclude.iter().any(|excluded| excluded == name);
        // A group takes its members with it.
        let around = |object| {
            std::iter::successors(Some(object), |object: &&BoardObject| scene.object(object.parent.as_deref()?))
                .take(scene.objects.len())
        };
        let excluded: HashSet<_> = scene.objects.iter()
            .filter(|object| !targets.contains(&object.id)
                && (excludes(object.kind.as_str()) || around(*object).any(|group| excludes(&group.id))))
            .map(|object| object.id.clone())
            .collect();
        // An arrow between two targets is part of what they show.
        let joins = |object: &&BoardObject| {
            !excluded.contains(&object.id)
                && object.arrow().and_then(|arrow| arrow.ends()).is_some_and(|(from, to)| targets.contains(from) && targets.contains(to))
        };
        let outline = match ask.target {
            Target::Rect(rect) => rect,
            _ => union(scene.objects.iter().filter(|object| targets.contains(&object.id) || joins(object)).filter_map(outline))
                .ok_or_else(|| Failure::new("not_found", "nothing to render: the targets have no area"))?,
        };
        Ok(Self {
            targets, excluded, outline, padding: ask.padding.unwrap_or(0.).max(0.), scale: ask.scale.unwrap_or(1.),
            full: ask.full == Some(true), plain: false,
        })
    }

    /// The picture of `shown` alone, with `scale` pixels to a point, but no side longer than `longest`.
    pub(super) fn alone(scene: &Scene, shown: HashSet<String>, scale: f64, longest: f64) -> Option<Self> {
        let outline = union(scene.objects.iter().filter(|object| shown.contains(&object.id)).filter_map(outline))?;
        let excluded = scene.objects.iter().map(|object| &object.id).filter(|id| !shown.contains(*id)).cloned().collect();
        let scale = scale.min(longest / outline.w.max(outline.h).max(1.));
        Some(Self { targets: shown, excluded, outline, padding: 0., scale, full: false, plain: true })
    }

    /// Whole points around `rect` and the room asked for.
    fn snapped(&self, rect: Frame) -> Frame {
        let [x, y] = [rect.x - self.padding, rect.y - self.padding].map(f64::floor);
        let [right, bottom] = [rect.x + rect.w + self.padding, rect.y + rect.h + self.padding].map(f64::ceil);
        Frame { x, y, w: (right - x).max(1.), h: (bottom - y).max(1.) }
    }

    fn scale(&self, region: Frame) -> f64 {
        self.scale.min((RENDERED / (region.w * region.h)).sqrt()).min(LONGEST / region.w.max(region.h))
    }

    /// Whether `object` shows in `region`.
    fn shows(&self, object: &BoardObject, region: Frame) -> bool {
        self.targets.contains(&object.id)
            || !self.excluded.contains(&object.id) && outline(object).is_some_and(|frame| frame.intersects(region))
    }
}

fn union(frames: impl Iterator<Item = Frame>) -> Option<Frame> {
    frames.reduce(|a, b| {
        let (x, y) = (a.x.min(b.x), a.y.min(b.y));
        Frame { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
    })
}

/// What an object covers: the stroke of a drawing, an arrow's head and its label reach out of its frame.
fn outline(object: &BoardObject) -> Option<Frame> {
    let frame = object.drawable_frame()?;
    let room = match object.kind {
        Kind::Shape if !object.is_ink() => 2.,
        _ if drawing(&object.kind) => 8.,
        _ => return Some(frame),
    };
    let frame = Frame { x: frame.x - room, y: frame.y - room, w: frame.w + 2. * room, h: frame.h + 2. * room };
    union([frame].into_iter().chain(chip_bounds(object, 1.)))
}

/// A terminal that a picture shows.
pub(super) struct Watched {
    pub(super) id: String,
    pub(super) until: Instant,
    pub(super) reply: Sender<Result<LentScreen, String>>,
}

/// What the window lends to a picture of one of its boards, which is made elsewhere.
pub(super) struct Studio {
    pub(super) engine: Engine,
    pub(super) painter: Painter,
    /// The turns of the pages that it draws.
    pub(super) turns: Arc<Semaphore>,
    pub(super) display: f32,
    pub(super) link: Link,
    /// Where the user left the pages, and the rows that they scrolled other tiles to.
    pub(super) left: HashMap<String, Memory>,
    pub(super) scrolled: HashMap<String, f64>,
    pub(super) terminals: Sender<Watched>,
}

enum Part {
    Page(Result<Rendered, Fault>),
    Browser(Result<Arc<RenderImage>, String>),
    Screen(Result<LentScreen, String>),
}

/// What the viewer off screen is given of the tiles.
#[derive(Default)]
struct Parts {
    stills: HashMap<String, Lent>,
    browsers: HashMap<String, Lent>,
    screens: HashMap<String, Result<LentScreen, String>>,
    told: HashMap<String, Told>,
}

impl Parts {
    fn add(&mut self, object: &BoardObject, part: Part) {
        let id = object.id.clone();
        let refused = |reason: &String| if reason == TIMED_OUT { State::LATE } else { State::Failed(reason.clone().into()) };
        let (state, content) = match part {
            Part::Page(Ok(page)) => {
                let state = match &page.problem {
                    _ if page.unsettled => State::Placeholder("the page did not finish in time".into()),
                    Some(problem) => State::Failed(problem.clone()),
                    None => State::Rendered,
                };
                self.stills.insert(id.clone(), (Some(page.image), page.problem));
                (state, page.content)
            }
            Part::Page(Err(fault)) => {
                let label = trouble(&fault);
                self.stills.insert(id.clone(), (None, Some(label.clone())));
                (if matches!(fault, Fault::Slow) { State::LATE } else { State::Failed(label) }, body_size(object))
            }
            Part::Browser(shot) => {
                let state = shot.as_ref().map_or_else(refused, |_| State::Rendered);
                self.browsers.insert(id.clone(), match shot {
                    Ok(image) => (Some(image), None),
                    Err(reason) => (None, Some(reason.into())),
                });
                (state, body_size(object))
            }
            Part::Screen(screen) => {
                let state = screen.as_ref().map_or_else(refused, |_| State::Rendered);
                self.screens.insert(id.clone(), screen);
                (state, body_size(object))
            }
        };
        self.told.insert(id, Told { state, content: Some(content) });
    }
}

/// A picture, and what is where on it.
pub(super) struct Shot {
    pub(super) picture: RgbaImage,
    region: Frame,
    pub(super) scale: f64,
    objects: Vec<Value>,
}

impl Studio {
    /// Answers `ask` for `board`, whose tab may be in the background.
    pub(super) async fn render(&self, board: &str, ask: &Ask) -> Result<Value, Failure> {
        let scene = self.scene(board).await?;
        let plan = Plan::new(&scene, ask)?;
        let Shot { picture, region, scale, objects } = self.shoot(scene, &plan, ask.timeout()).await?;
        let (width, height) = picture.dimensions();
        let format = ask.format.as_deref().unwrap_or("png");
        Ok(json!({
            "format": format, "width": width, "height": height, "canvasRect": region, "scale": scale,
            "objects": objects, "data": encoded(picture, format)?,
        }))
    }

    pub(super) async fn scene(&self, board: &str) -> Result<Scene, Failure> {
        board_scene(&self.link, board).await
            .map_err(|error| Failure::unavailable(format!("cannot read board {board}: {error}")))
    }

    pub(super) async fn shoot(&self, mut scene: Scene, plan: &Plan, limit: Duration) -> Result<Shot, Failure> {
        let region = plan.snapped(plan.outline);
        // The pages' time starts once there is a browser to load them, which stays until the end.
        let mut paged = scene.objects.iter().filter(|object| rendered(&object.kind) && plan.shows(object, region));
        let _lease = if paged.next().is_some() { self.engine.lease(self.display).await.ok() } else { None };
        let until = Instant::now() + limit;
        let mut parts = Parts::default();
        let named = |object: &&BoardObject| plan.targets.contains(&object.id);
        self.fetch(&scene, &mut parts, scene.objects.iter().filter(named), plan.scale(region), plan.full, until).await;
        // The room that they have before they show all of it.
        let bodies: HashMap<_, _> = scene.objects.iter().filter(named).map(|object| (object.id.clone(), body_size(object))).collect();
        if plan.full {
            if scene.objects.iter().any(|object| named(&object) && matches!(object.kind, Kind::Note | Kind::Code | Kind::Changes | Kind::Question)) {
                let view = View { region, scale: 1., hidden: scene.objects.iter().filter(|object| !named(object)).map(|object| object.id.clone()).collect(), plain: true };
                let Drawn { scene: back, tiles, .. } = self.painter.draw(self.order(scene, &parts, view, HashSet::new(), false, until)).await
                    .map_err(Failure::unavailable)?;
                scene = back;
                parts.told.extend(tiles);
            }
            for object in scene.objects.iter_mut().filter(|object| plan.targets.contains(&object.id)) {
                let Some([w, h]) = parts.told.get(&object.id).and_then(|told| told.content) else { continue };
                if object.kind == Kind::Code {
                    object.frame.w = object.frame.w.max(w.min(TALLEST) + 2.);
                }
                object.frame.h = object.frame.h.max(h.min(TALLEST * object.content_zoom) + TILE_HEADER + 2.);
            }
            // They reach over the tiles beside them, which would hide what is asked for.
            scene.objects.sort_by_key(|object| named(&object));
        }
        let grown = union(scene.objects.iter().filter(named).filter_map(outline).chain([plan.outline])).unwrap();
        let region = plan.snapped(grown);
        let scale = plan.scale(region);
        let others = scene.objects.iter().filter(|object| !named(object) && plan.shows(object, region));
        self.fetch(&scene, &mut parts, others, scale, false, until).await;

        let view = View { region, scale, hidden: plan.excluded.clone(), plain: plan.plain };
        let whole = if plan.full { plan.targets.clone() } else { HashSet::new() };
        let order = self.order(scene, &parts, view, whole, true, until);
        let Drawn { scene, picture, tiles } = self.painter.draw(order).await.map_err(Failure::unavailable)?;
        let picture = picture.ok_or_else(|| Failure::new("internal", "nothing was drawn"))?;
        for (id, told) in tiles {
            // How much there is was measured before the tile grew by it.
            let content = parts.told.remove(&id).and_then(|told| told.content).or(told.content);
            parts.told.insert(id, Told { state: told.state, content });
        }
        let objects = scene.objects.iter().filter(|object| plan.shows(object, region))
            .filter_map(|object| {
                let body = bodies.get(&object.id).copied().unwrap_or_else(|| body_size(object));
                said(object, parts.told.get(&object.id), body, region, scale, picture.dimensions())
            })
            .collect();
        Ok(Shot { picture, region, scale, objects })
    }

    fn order(&self, scene: Scene, parts: &Parts, view: View, whole: HashSet<String>, drawn: bool, until: Instant) -> Order {
        let scrolled = self.scrolled.iter().filter(|(id, _)| !whole.contains(*id)).map(|(id, row)| (id.clone(), *row)).collect();
        Order {
            link: self.link.clone(), scene, view, whole, drawn,
            stills: parts.stills.clone(), browsers: parts.browsers.clone(), screens: parts.screens.clone(),
            scrolled, until: until.max(Instant::now() + READ),
        }
    }

    /// Gets what `objects` show that the viewer off screen does not read for itself.
    async fn fetch<'a>(
        &self, scene: &Scene, parts: &mut Parts, objects: impl Iterator<Item = &'a BoardObject>, scale: f64, full: bool,
        until: Instant,
    ) {
        let tasks = Executor::new();
        let asked: Vec<_> = objects.filter(|object| object.problem().is_none()).filter_map(|object| {
            let part = match object.kind {
                Kind::Html | Kind::Video => tasks.spawn(async move { Part::Page(self.page(scene, object, scale, full, until).await) }),
                Kind::Browser => tasks.spawn(async move { Part::Browser(self.browser(object, until).await) }),
                Kind::Terminal => tasks.spawn(async move { Part::Screen(self.screen(object, until).await) }),
                _ => return None,
            };
            Some((object, part))
        }).collect();
        tasks.run(async {
            for (object, part) in asked {
                parts.add(object, part.await);
            }
        }).await;
    }

    async fn page(&self, scene: &Scene, object: &BoardObject, scale: f64, full: bool, until: Instant) -> Result<Rendered, Fault> {
        let _turn = self.turns.acquire().await;
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Fault::Slow);
        }
        let mut memory = self.left.get(&object.id).copied().unwrap_or_default();
        if full {
            memory.scroll = 0.;
        }
        let source = source(scene, &object.id, self.link.clone(), body_size(object));
        within(left + LATE, async {
            let lease = self.engine.lease(self.display).await?;
            web_page::render(lease, source, scale, full, memory, until).await
        }).await.unwrap_or(Err(Fault::Slow))
    }

    /// The page of a browser tile as it shows now on the machine that draws it, which may be this one.
    async fn browser(&self, object: &BoardObject, until: Instant) -> Result<Arc<RenderImage>, String> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(rename = "png_base64")]
            data: String,
        }
        let call = json!({"id": object.id, "method": "browser.screenshot", "params": {}});
        let page = within(until.saturating_duration_since(Instant::now()) + LATE, api_call(&self.link, "browser.call", call)).await
            .ok_or_else(|| TIMED_OUT.to_owned())?
            .map_err(|error| error.to_string())?;
        let Page { data } = serde_json::from_value(page).map_err(|_| "the page gave no picture".to_owned())?;
        web_engine::image(&data, image::ImageFormat::Png, RENDERED).ok_or_else(|| "the page gave no picture".to_owned())
    }

    async fn screen(&self, object: &BoardObject, until: Instant) -> Result<LentScreen, String> {
        let (reply, screen) = channel::bounded(1);
        let _ = self.terminals.try_send(Watched { id: object.id.clone(), until, reply });
        within(until.saturating_duration_since(Instant::now()), screen.recv()).await
            .ok_or_else(|| TIMED_OUT.to_owned())?
            .unwrap_or_else(|_| Err("the window closed".into()))
    }
}

/// What the reply says of an object, whose body is `body` large at 100% before all of its content shows.
fn said(object: &BoardObject, told: Option<&Told>, body: [f64; 2], region: Frame, scale: f64, (width, height): (u32, u32)) -> Option<Value> {
    let frame = outline(object)?;
    let edge = |at: f64, most: u32, round: fn(f64) -> f64| round(at * scale).clamp(0., f64::from(most));
    let [x, y] = [edge(frame.x - region.x, width, f64::floor), edge(frame.y - region.y, height, f64::floor)];
    let [right, bottom] = [
        edge(frame.x + frame.w - region.x, width, f64::ceil), edge(frame.y + frame.h - region.y, height, f64::ceil),
    ];
    let (state, reason) = match told.map(|told| &told.state) {
        None | Some(State::Rendered) => ("rendered", None),
        Some(State::Placeholder(reason)) => ("placeholder", Some(reason)),
        Some(State::Failed(reason)) => ("failed", Some(reason)),
    };
    let mut said = json!({
        "id": object.id, "type": object.kind.as_str(), "state": state,
        "pixelRect": {"x": x, "y": y, "w": right - x, "h": bottom - y},
    });
    if let Some(reason) = reason {
        said["reason"] = reason.as_str().into();
    }
    if let Some([w, h]) = told.and_then(|told| told.content) {
        said["contentSize"] = json!({"w": w, "h": h});
        let [x, y] = [w - body[0], h - body[1]].map(|more| more.round().max(0.));
        if x > 0. || y > 0. {
            said["overflow"] = json!({"x": x, "y": y});
        }
    }
    Some(said)
}

/// The file of a picture, in base64.
pub(super) fn encoded(picture: RgbaImage, format: &str) -> Result<String, Failure> {
    let mut bytes = Vec::new();
    if format == "jpeg" {
        let picture = image::DynamicImage::ImageRgba8(picture).into_rgb8();
        picture.write_with_encoder(JpegEncoder::new_with_quality(&mut bytes, 90))
    } else {
        picture.write_with_encoder(PngEncoder::new(&mut bytes))
    }.map_err(|err| Failure::new("internal", format!("image encoding failed: {err}")))?;
    Ok(STANDARD.encode(bytes))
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

    fn plan(scene: &Scene, params: Value) -> Result<Plan, &'static str> {
        Plan::new(scene, &serde_json::from_value(params).unwrap()).map_err(|failure| failure.code)
    }

    #[test]
    fn a_reply_places_each_object_and_says_what_its_tile_hides() {
        let scene = scene(json!([tile("obj_page", "html", [10.5, 20., 100., 78.], json!({"html": "x"}))]));
        let region = plan(&scene, json!({"target": {"x": 10, "y": 20, "w": 240, "h": 78}})).unwrap().outline;
        let reply = |told: Told| said(&scene.objects[0], Some(&told), [98., 50.], region, 2., (480, 156)).unwrap();
        assert_eq!(reply(Told { state: State::Rendered, content: Some([98., 130.4]) }), json!({
            "id": "obj_page", "type": "html", "state": "rendered", "pixelRect": {"x": 1., "y": 0., "w": 200., "h": 156.},
            "contentSize": {"w": 98., "h": 130.4}, "overflow": {"x": 0., "y": 80.},
        }));
        let late = reply(Told { state: State::LATE, content: Some([98., 50.]) });
        assert_eq!((&late["state"], &late["reason"], &late["overflow"]), (&json!("placeholder"), &json!("timed out"), &Value::Null));
    }

    #[test]
    fn a_picture_has_its_limits_and_the_room_asked_for_around_its_target() {
        let scene = scene(json!([tile("obj_note", "note", [0., 0., 100., 78.], json!({"markdown": "x"}))]));
        let plan = plan(&scene, json!({"target": "obj_note", "padding": 4})).unwrap();
        assert_eq!(plan.snapped(plan.outline), Frame { x: -4., y: -4., w: 108., h: 86. });
        let scale = |w: f64, h: f64| plan.scale(Frame { x: 0., y: 0., w, h });
        assert_eq!(scale(100., 32_768.), 0.5);
        assert_eq!(scale(16_000., 8_000.), 0.5);
    }

    #[test]
    fn a_group_takes_its_members_out_and_an_arrow_between_two_targets_is_in_the_picture() {
        let mut objects = json!([
            tile("obj_a", "note", [0., 40., 100., 60.], json!({"markdown": "a"})),
            tile("obj_b", "note", [0., 300., 100., 60.], json!({"markdown": "b"})),
            tile("obj_group", "group", [0., 0., 200., 200.], json!({"title": "Cards"})),
            tile("obj_arrow", "arrow", [50., 100., 400., 200.], json!({"from": {"object": "obj_a"}, "to": {"object": "obj_b"}})),
        ]);
        objects[0]["parent"] = "obj_group".into();
        let scene = scene(objects);
        let rect = json!({"x": 0, "y": 0, "w": 200, "h": 200});
        let excluded = |params: Value| plan(&scene, params).map(|plan| {
            let mut ids: Vec<_> = plan.excluded.into_iter().collect();
            ids.sort();
            ids
        });
        assert_eq!(excluded(json!({"target": "obj_gone"})), Err("not_found"));
        assert_eq!(excluded(json!({"target": rect, "exclude": ["obj_group"]})).unwrap(), ["obj_a", "obj_group"]);
        assert_eq!(excluded(json!({"target": "obj_a", "exclude": ["note", "obj_group"]})).unwrap(), ["obj_b", "obj_group"]);
        assert!(plan(&scene, json!({"target": ["obj_a", "obj_b"]})).unwrap().outline.w > 400.);
        assert_eq!(plan(&scene, json!({"target": ["obj_a", "obj_b"], "exclude": ["arrow"]})).unwrap().outline.w, 100.);
        let alone = Plan::alone(&scene, HashSet::from(["obj_a".to_owned()]), 2., 100.).unwrap();
        assert_eq!((alone.scale, alone.excluded.len(), alone.shows(&scene.objects[2], alone.outline)), (1., 3, false));
    }
}
