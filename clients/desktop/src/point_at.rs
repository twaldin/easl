//! Pointing at a thing on the board for the next prompt. With the chord held, the thing under the pointer
//! has an outline, and a click adds it to the prompt or takes it out: a line of code, a block of a note, an
//! element of a page, a command, a drawing, a group, or else the whole tile. Nothing under the pointer hears
//! of that click.

use super::code_tiles::Layout as CodeLayout;
use super::mentions::{self, Element, Mention};
use super::note_markdown::heads_table;
use super::note_tiles::Layout as NoteLayout;
use super::{BODY_ZOOM, CanvasHit, IMAGE_CAPTION, Pointer, Viewer, composer, drawing, graph_body, in_card, marquee_hits, pixels, radius, xy};
use crate::palette::{ACCENT, rgb, tint};
use crate::terminal::Block;
use easl_desktop::{BoardObject, Fill, Frame, Kind, NoteLines, Scene, ShapeKind};
use gpui::{Context, Div, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, Window, div, prelude::*};
use serde_json::Value;
use smol::{channel::Receiver, future};
use std::ops::{Range, RangeInclusive};
use std::pin::pin;
use std::rc::Rc;
use std::time::Duration;

/// How long the chord is held over a pointer at rest before the outline shows: it is also the start of
/// shortcuts, which should not flash it.
const REST: Duration = Duration::from_millis(150);
/// How long a page may take to say what is under the pointer before its whole tile has the outline.
const SOON: Duration = Duration::from_millis(80);
/// How soon a page that did not say what is under the pointer is asked again.
const AGAIN: Duration = Duration::from_millis(250);
/// How thick an outline is.
const LINE: f64 = 2.;
/// How far a pointer may be from a line that is drawn, and still be on it.
const SLACK: f64 = 5.;

/// Finds what of a page an agent is told of.
const ELEMENT: &str = include_str!("point_at.js");

/// Hyper is Ctrl+Alt+Super (Command on macOS), with or without Shift.
/// Ctrl+Alt alone still points off macOS.
fn chord(modifiers: Modifiers) -> bool {
    modifiers.control && modifiers.alt && !types() && if modifiers.platform {
        cfg!(any(target_os = "linux", target_os = "macos"))
    } else {
        !cfg!(target_os = "macos") && !modifiers.shift
    }
}

/// Whether Ctrl and Alt are down only as AltGr is, which types a character: Windows reports it as both.
#[cfg(windows)]
fn types() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_RMENU};
    // SAFETY: it reads the state of a key, and takes no pointer.
    unsafe { GetKeyState(VK_RMENU.into()) < 0 }
}

#[cfg(not(windows))]
fn types() -> bool {
    false
}

/// Whether a page shows in a tile of this kind, with elements to name. A video is no more than itself.
fn paged(kind: &Kind) -> bool {
    matches!(kind, Kind::Browser | Kind::Html)
}

#[derive(Clone, PartialEq)]
struct Thing {
    mention: Rc<Mention>,
    /// Where it is on screen, and how round its corners are there.
    frame: Frame,
    radius: f64,
}

impl Thing {
    /// Lines of a tile, or an element of its page. The outline is over and under them, not over their words.
    fn lines(mention: Mention, frame: Frame) -> Self {
        Self::known(Rc::new(mention), frame)
    }

    fn known(mention: Rc<Mention>, frame: Frame) -> Self {
        Self { mention, frame: Frame { y: frame.y - LINE, h: frame.h + 2. * LINE, ..frame }, radius: 3. }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Held {
    #[default]
    No,
    /// Down, and outlines nothing before the pointer moves, or, while this holds, a moment has passed.
    Rests(bool),
    Points,
}

enum Press {
    /// On a line of the code tile `tile`: the lines up to the pointer.
    Lines { tile: String, first: usize },
    /// On what is empty: the objects in the area to the pointer.
    Area(Pointer),
    /// On this, while the pointer stays on it.
    Thing(Option<Rc<Mention>>),
    /// On this page or terminal, which is asked what is there as the button comes up.
    Inside(String),
}

#[derive(Default)]
pub(super) struct PointAt {
    held: Held,
    thing: Option<Thing>,
    press: Option<Press>,
    look: Option<Look>,
}

/// What a page or a terminal says is under the pointer, which only it can tell.
struct Look {
    tile: String,
    /// Where it was asked last, or None to ask it again, and whether it has yet to say.
    spot: Option<Spot>,
    asks: bool,
    /// What it said last. The outer None: nothing yet.
    said: Option<Option<(Rc<Mention>, Part)>>,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Spot {
    /// A point of a page.
    Page([f64; 2]),
    /// A row of a terminal that shows, and the first of those from the first that it keeps.
    Row(u16, usize),
}

/// Where in its tile a thing is.
#[derive(Clone)]
enum Part {
    /// In a page's own pixels.
    Page(Frame),
    Rows(Range<u16>),
}

/// What a tile was asked, whose answer comes.
enum Answer {
    Page(Receiver<Value>),
    Terminal(Receiver<Option<Block>>),
}

enum Said {
    Element(Element),
    Block(Block),
}

impl Answer {
    /// The outer None: it did not say, as a page does not that has yet to load.
    async fn said(self) -> Option<Option<Said>> {
        Some(match self {
            Self::Page(said) => serde_json::from_value::<Option<Element>>(said.recv().await.ok()?).ok()?.map(Said::Element),
            Self::Terminal(said) => said.recv().await.ok()?.map(Said::Block),
        })
    }
}

impl Said {
    /// The thing in `tile` that it is, if there is something to say of it.
    fn thing(self, tile: &BoardObject) -> Option<(Rc<Mention>, Part)> {
        let (mention, part) = match self {
            Self::Element(element) => (Mention::element(tile, &element), Part::Page(element.area)),
            Self::Block(Block { command, output, rows }) => (Mention::command(tile, &command, &output)?, Part::Rows(rows)),
        };
        Some((Rc::new(mention), part))
    }
}

/// What Mention adds to the prompt.
pub(super) enum Asked {
    Known(Rc<Mention>),
    /// What the tile has there, or, without a place, where the keyboard is in it. Only the tile can say, and
    /// it is the whole tile if that has nothing to say.
    Tile { id: String, at: Option<Spot> },
}

impl Asked {
    /// What a menu calls it, if it is a thing in its tile.
    pub(super) fn noun(&self) -> Option<String> {
        match self {
            Self::Known(mention) => mention.noun(),
            Self::Tile { at, .. } => at.is_some().then(|| "Element".into()),
        }
    }
}

impl Viewer {
    /// Follows the chord as `modifiers` have it.
    pub(super) fn point_keys(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        match (chord(modifiers), self.point.held) {
            (true, Held::No) => {
                self.point.held = Held::Rests(true);
                cx.spawn(async move |viewer, cx| {
                    cx.background_executor().timer(REST).await;
                    let _ = viewer.update(cx, |viewer, cx| {
                        if viewer.point.held == Held::Rests(true) {
                            viewer.point.held = Held::Points;
                            cx.notify();
                        }
                    });
                }).detach();
            }
            (false, Held::Rests(_) | Held::Points) => {
                self.point.held = Held::No;
                // A press ends as the button comes up.
                if self.point.press.is_none() {
                    self.point.look = None;
                    if self.point.thing.take().is_some() {
                        cx.notify();
                    }
                }
            }
            _ => {}
        }
    }

    /// A key with the chord down is a shortcut's: the outline goes until the pointer moves. Returns whether
    /// it was Escape, which then does no more than that.
    pub(super) fn point_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.point.held == Held::No && self.point.press.is_none() {
            return false;
        }
        self.point.held = Held::Rests(false);
        let shown = self.point.press.take().is_some() | self.point.thing.take().is_some();
        if shown {
            cx.notify();
        }
        shown && key == "escape"
    }

    /// Whether `at` is on the board, and not on what lies over it.
    fn points_at_board(&self, at: [f64; 2], window: &Window) -> bool {
        self.viewport(window).contains(at) && !self.over_panel(at, window) && self.drag.is_none()
            && !self.dialogs().into_iter().any(|open| open)
    }

    pub(super) fn point_press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let at = xy(event.position);
        if event.button != MouseButton::Left || !chord(event.modifiers) || !self.points_at_board(at, window) {
            return false;
        }
        self.point.held = Held::Points;
        self.point_to(at, window, cx);
        let Some(scene) = &self.scene else { return false };
        let asked = self.tile_at(scene, at).filter(|tile| {
            // A drawing over it is what the pointer is on.
            self.point.thing.as_ref().is_none_or(|thing| thing.mention.tile() == tile.id)
                && (paged(&tile.kind) || self.point.look.is_some())
        });
        self.point.press = Some(match (&self.point.thing, asked) {
            (_, Some(tile)) => Press::Inside(tile.id.clone()),
            (None, None) => Press::Area(Pointer::new(at)),
            (thing, None) => thing.as_ref().and_then(|thing| scene.object(thing.mention.tile())).and_then(|tile| {
                let first = self.code_line(tile, at)?;
                Some(Press::Lines { tile: tile.id.clone(), first })
            }).unwrap_or_else(|| Press::Thing(thing.as_ref().map(|thing| thing.mention.clone()))),
        });
        cx.notify();
        true
    }

    /// Returns whether the pointer points, so that nothing under it follows it.
    pub(super) fn point_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.point_keys(event.modifiers, cx);
        if self.point.held == Held::No && self.point.press.is_none() {
            return false;
        }
        let at = xy(event.position);
        if self.point.press.is_none() {
            if !self.points_at_board(at, window) {
                self.point.look = None;
                if self.point.thing.take().is_some() {
                    cx.notify();
                }
                return false;
            }
            self.point.held = Held::Points;
        }
        self.point_to(at, window, cx);
        true
    }

    pub(super) fn point_release(&mut self, at: [f64; 2], window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.point.press.is_none() {
            return false;
        }
        self.point_to(at, window, cx);
        let asked = match self.point.press.take() {
            Some(Press::Thing(mention)) => mention.map(Asked::Known),
            Some(Press::Inside(id)) => self.scene.as_ref()
                .and_then(|scene| self.tile_at(scene, at).filter(|tile| tile.id == id))
                .and_then(|tile| self.asked_at(tile, at)),
            _ => self.point.thing.as_ref().map(|thing| Asked::Known(thing.mention.clone())),
        };
        if self.point.held == Held::No {
            self.point.thing = None;
        }
        if let Some(asked) = asked {
            self.mention(asked, cx);
        }
        cx.notify();
        true
    }

    /// Outlines what the pointer at `at` is on, or what it went over since the press.
    fn point_to(&mut self, at: [f64; 2], window: &mut Window, cx: &mut Context<Self>) {
        self.look(at, window, cx);
        // A page that rests starts, as for a pointer without the chord.
        self.web_hover(at, self.point.look.is_none(), window, cx);
        let mut press = self.point.press.take();
        let thing = match &mut press {
            None => self.thing_at(at),
            Some(Press::Lines { tile, first }) => self.scene.as_ref().and_then(|scene| {
                let tile = scene.object(tile)?;
                let layout = self.code_layout(tile)?;
                let y = at[1].clamp(layout.rows.y, layout.rows.y + layout.rows.h - 0.01);
                let last = self.code.row_at(&tile.id, layout, [layout.rows.x, y])?.0;
                self.code_thing(scene, tile, layout, (*first).min(last)..=(*first).max(last))
            }),
            Some(Press::Area(pointer)) => {
                pointer.motion(at);
                pointer.bounds(self.viewport(window)).and_then(|area| {
                    let within: Vec<_> = self.scene.as_ref()?.on_board()
                        .filter(|object| marquee_hits(area, object, self.camera.screen_frame(object.frame), self.camera)).collect();
                    Some(Thing { mention: Rc::new(mentions::of(&within)?), frame: area, radius: 0. })
                })
            }
            Some(Press::Inside(tile)) => self.thing_at(at).filter(|thing| thing.mention.tile() == tile),
            Some(Press::Thing(pressed)) => {
                let thing = self.thing_at(at).filter(|thing| Some(&thing.mention) == pressed.as_ref());
                if thing.is_none() {
                    *pressed = None;
                }
                thing
            }
        };
        self.point.press = press;
        if self.point.thing != thing {
            self.point.thing = thing;
            cx.notify();
        }
    }

    /// Outlines what the pointer is on in the next frame: the board may have moved under it.
    pub(super) fn point_again(&mut self, window: &Window) {
        if self.point.press.is_none() && self.point.held != Held::No {
            let at = xy(window.mouse_position());
            let points = self.point.held == Held::Points && window.is_window_hovered() && self.points_at_board(at, window);
            self.point.thing = if points { self.thing_at(at) } else { None };
        }
    }

    pub(super) fn draw_pointed(&self) -> Option<Div> {
        self.point.thing.as_ref().map(|Thing { frame, radius, .. }| {
            div().absolute()
                .left(pixels(frame.x)).top(pixels(frame.y)).w(pixels(frame.w)).h(pixels(frame.h))
                .rounded(pixels(*radius)).border(pixels(LINE)).border_color(rgb(ACCENT)).bg(tint(ACCENT, 0x1c))
        })
    }

    /// The place in `tile` of `at` on screen, if only the tile can tell what is there.
    fn spot(&self, tile: &BoardObject, at: [f64; 2]) -> Option<Spot> {
        match tile.kind {
            _ if self.camera.zoom() < BODY_ZOOM => None,
            Kind::Terminal => self.terminal_row(tile, at).map(|(row, first)| Spot::Row(row, first)),
            _ if paged(&tile.kind) => self.page_point(tile, at).map(Spot::Page),
            _ => None,
        }
    }

    /// Asks `tile` what is at `spot`, with the pixel of a picture there if `pixels`, or without a spot what
    /// the keyboard is on.
    fn ask(&self, tile: &BoardObject, spot: Option<Spot>, pixels: bool) -> Option<Answer> {
        let call = match spot {
            _ if tile.kind == Kind::Terminal => {
                let row = if let Some(Spot::Row(row, _)) = spot { Some(row) } else { None };
                return self.ask_terminal(&tile.id, row).map(Answer::Terminal);
            }
            Some(Spot::Page([x, y])) => format!("{ELEMENT}({x}, {y}, {pixels})"),
            _ => format!("{ELEMENT}()"),
        };
        self.ask_page(tile, call).map(Answer::Page)
    }

    /// Asks the tile at `at` on screen what the pointer is on there, if only it can tell.
    fn look(&mut self, at: [f64; 2], window: &mut Window, cx: &mut Context<Self>) {
        let tile = self.scene.as_ref().and_then(|scene| self.tile_at(scene, at));
        let Some((tile, spot)) = tile.and_then(|tile| Some((tile, self.spot(tile, at)?))) else {
            self.point.look = None;
            return;
        };
        let before = self.point.look.as_ref().filter(|look| look.tile == tile.id);
        if before.is_some_and(|look| look.asks || look.spot == Some(spot)) {
            return;
        }
        let answer = self.ask(tile, Some(spot), false);
        let (id, said) = (tile.id.clone(), before.and_then(|look| look.said.clone()));
        self.point.look = Some(Look { tile: id.clone(), spot: Some(spot), asks: true, said });
        cx.spawn_in(window, async move |viewer, cx| {
            let mut answer = pin!(async {
                match answer {
                    Some(answer) => answer.said().await,
                    None => None,
                }
            });
            let soon = future::or(async { Some(answer.as_mut().await) }, async {
                cx.background_executor().timer(SOON).await;
                None
            }).await;
            let said = match soon {
                Some(said) => said,
                None => {
                    // The tile as a whole has the outline until then.
                    let _ = viewer.update_in(cx, |viewer, window, cx| {
                        if let Some(look) = viewer.point.look.as_mut().filter(|look| look.tile == id) {
                            look.said.get_or_insert(None);
                            viewer.point_on(window, cx);
                        }
                    });
                    answer.await
                }
            };
            let silent = said.is_none();
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                let tile = viewer.scene.as_ref().and_then(|scene| scene.object(&id));
                let said = tile.zip(said.flatten()).and_then(|(tile, said)| said.thing(tile));
                let Some(look) = viewer.point.look.as_mut().filter(|look| look.tile == id) else { return };
                (look.asks, look.said) = (false, Some(said));
                viewer.point_on(window, cx);
            });
            if !silent {
                return;
            }
            // It may still start.
            cx.background_executor().timer(AGAIN).await;
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                if let Some(look) = viewer.point.look.as_mut().filter(|look| look.tile == id && !look.asks) {
                    look.spot = None;
                    viewer.point_on(window, cx);
                }
            });
        }).detach();
    }

    /// Outlines what the pointer is on now.
    fn point_on(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.point.held == Held::Points && self.point.press.is_none() {
            self.point_to(xy(window.mouse_position()), window, cx);
        }
    }

    /// What Mention adds for `tile` with the pointer at `at` on screen.
    pub(super) fn asked_at(&self, tile: &BoardObject, at: [f64; 2]) -> Option<Asked> {
        // A click on a page also names the pixel of a picture that it is on.
        let ask = || Some(Asked::Tile { id: tile.id.clone(), at: Some(self.spot(tile, at)?) });
        let known = || self.thing_at(at).map(|thing| thing.mention).filter(|mention| mention.tile() == tile.id).map(Asked::Known);
        if paged(&tile.kind) { ask().or_else(known) } else { known().or_else(ask) }
    }

    /// Adds what is `asked` for to the prompt, or takes it out if it is there.
    pub(super) fn mention(&mut self, asked: Asked, cx: &mut Context<Self>) {
        let (id, at) = match asked {
            Asked::Known(mention) => return self.toggle_mention(Rc::unwrap_or_clone(mention), cx),
            Asked::Tile { id, at } => (id, at),
        };
        let answer = self.scene.as_ref().and_then(|scene| self.ask(scene.object(&id)?, at, true));
        let link = self.link;
        cx.spawn(async move |viewer, cx| {
            let said = match answer {
                Some(answer) => answer.said().await,
                None => None,
            };
            let _ = viewer.update(cx, |viewer, cx| {
                let tile = viewer.scene.as_ref().filter(|_| viewer.link == link).and_then(|scene| scene.object(&id));
                if let Some(tile) = tile {
                    let thing = said.flatten().and_then(|said| said.thing(tile)).map(|(mention, _)| Rc::unwrap_or_clone(mention));
                    let row = || match at {
                        Some(Spot::Row(row, _)) => Some(Mention::rows(tile, &viewer.terminal_rows(tile)?, row.into())),
                        _ => None,
                    };
                    let mention = thing.or_else(row).unwrap_or_else(|| composer::whole(tile));
                    viewer.toggle_mention(mention, cx);
                }
            });
        }).detach();
    }

    /// The thing at `at` on screen: a drawing, a thing in a tile or the tile, or the group around.
    fn thing_at(&self, at: [f64; 2]) -> Option<Thing> {
        let scene = self.scene.as_ref().filter(|scene| !scene.closed)?;
        let zoom = self.camera.zoom();
        let drawn = self.arrow_in(scene, at, None).or_else(|| self.painted_at(scene, at));
        let hit = drawn.or_else(|| Self::object_at(scene, self.camera, CanvasHit::Select { shapes: true }, None, at, None));
        if let Some(object) = hit.filter(|object| object.kind != Kind::Group) {
            if drawing(&object.kind) {
                return self.drawn_thing(scene, object);
            }
            // The page or the terminal is about to say.
            if self.point.look.as_ref().is_some_and(|look| look.tile == object.id && look.said.is_none()) {
                return None;
            }
            return self.inner_thing(scene, object, at).or_else(|| {
                let frame = self.camera.screen_frame(object.frame);
                Some(Thing { mention: Rc::new(composer::whole(object)), frame, radius: radius(frame, false, zoom) })
            });
        }
        let group = scene.on_board()
            .filter(|object| object.kind == Kind::Group && in_card(self.camera.screen_frame(object.frame), true, zoom, at))
            .min_by(|a, b| (a.frame.w * a.frame.h).total_cmp(&(b.frame.w * b.frame.h)))?;
        let frame = self.camera.screen_frame(group.frame);
        Some(Thing { mention: Rc::new(mentions::group(scene, group)?), frame, radius: radius(frame, true, zoom) })
    }

    /// The shape at `at` that is painted there: its line, its text, or its fill.
    fn painted_at<'a>(&self, scene: &'a Scene, at: [f64; 2]) -> Option<&'a BoardObject> {
        scene.objects.iter().rev().find(|object| {
            let Some(shape) = object.shape() else { return false };
            let frame = self.camera.screen_frame(object.frame);
            if object.is_ink() {
                let zoom = self.camera.zoom();
                return shape.ink.hits([(at[0] - frame.x) / zoom, (at[1] - frame.y) / zoom], SLACK / zoom);
            }
            let within = Frame { x: frame.x + SLACK, y: frame.y + SLACK, w: frame.w - 2. * SLACK, h: frame.h - 2. * SLACK };
            frame.contains(at) && (shape.fill != Fill::None || shape.kind == ShapeKind::Text || !within.contains(at))
        })
    }

    /// A drawing with what is drawn with it ([`mentions::drawing`]).
    fn drawn_thing(&self, scene: &Scene, object: &BoardObject) -> Option<Thing> {
        let (mention, parts) = mentions::drawing(scene, object, &self.selection);
        let frames = parts.iter().map(|part| match part.arrow() {
            Some(arrow) => around(arrow.path().iter().map(|[x, y]| Frame { x: *x, y: *y, w: 0., h: 0. })),
            None => Some(part.frame),
        });
        let frame = self.camera.screen_frame(around(frames.flatten())?);
        let frame = Frame { x: frame.x - SLACK, y: frame.y - SLACK, w: frame.w + 2. * SLACK, h: frame.h + 2. * SLACK };
        Some(Thing { mention: Rc::new(mention), frame, radius: 4. })
    }

    /// The thing at `at` in `tile`, if it is on one.
    fn inner_thing(&self, scene: &Scene, tile: &BoardObject, at: [f64; 2]) -> Option<Thing> {
        if self.camera.zoom() < BODY_ZOOM {
            return None;
        }
        match tile.kind {
            Kind::Code => {
                let (layout, line) = (self.code_layout(tile)?, self.code_line(tile, at)?);
                let lines = self.code_input.selected_lines(&tile.id).filter(|lines| lines.contains(&line));
                self.code_thing(scene, tile, layout, lines.unwrap_or(line..=line))
            }
            Kind::Note => {
                let layout = NoteLayout::new(self.camera.screen_frame(tile.frame), self.camera.zoom(), tile.content_zoom)?;
                if self.edits.texts.typing(&tile.id).is_some() {
                    return None;
                }
                let (markdown, lines, place) = self.notes.block_at(tile, layout, at)?;
                let frame = self.notes.frame_of(tile, layout, &place.lines)?;
                Some(Thing::lines(Mention::note(tile, markdown, lines, &place), frame))
            }
            Kind::Terminal => {
                let (row, _) = self.terminal_row(tile, at)?;
                let selected = self.terminal_selected_text(&tile.id).map(|text| Rc::new(Mention::selected(tile, &text)));
                let (mention, rows) = if let Some(selected) = selected {
                    (selected, self.terminal_selected_rows(tile)?)
                } else if let Some((mention, Part::Rows(rows))) = self.said_of(tile) {
                    (mention, rows)
                } else {
                    (Rc::new(Mention::rows(tile, &self.terminal_rows(tile)?, row.into())), row..row + 1)
                };
                Some(Thing::known(mention, self.terminal_area(tile, &rows)?))
            }
            Kind::Image => {
                let zoom = self.camera.zoom();
                let mut body = graph_body(self.camera.screen_frame(tile.frame), zoom);
                if tile.image_caption.is_some() && body.h >= 2. * IMAGE_CAPTION * zoom {
                    body.h -= IMAGE_CAPTION * zoom;
                }
                let (frame, pixel) = self.images.pixel_at(&tile.id, body, zoom, at)?;
                Some(Thing { mention: Rc::new(Mention::pixel(tile, tile.media_path.as_deref()?, pixel)), frame, radius: 0. })
            }
            Kind::Diagram => {
                let (code, line, frame) = self.code_node(tile, at)?;
                let mention = Mention::node(tile, code, line);
                Some(if line.is_some() { Thing::lines(mention, frame) } else {
                    Thing { mention: Rc::new(mention), frame, radius: 6. * self.camera.zoom() }
                })
            }
            Kind::Changes => {
                let layout = self.changes_layout(&tile.id)?;
                let (hunk, line) = self.changes.hunk_at(&tile.id, layout, at)?;
                let frame = self.changes.hunk_area(&tile.id, layout, hunk, line)?;
                Some(Thing::lines(self.change_mention(tile, hunk, line.map(|line| line..line + 1))?, frame))
            }
            _ if paged(&tile.kind) => {
                let Some((mention, Part::Page(area))) = self.said_of(tile) else { return None };
                Some(Thing::known(mention, self.page_area(tile, area)?))
            }
            _ => None,
        }
    }

    /// The thing that `tile` said last is under the pointer.
    fn said_of(&self, tile: &BoardObject) -> Option<(Rc<Mention>, Part)> {
        self.point.look.as_ref().filter(|look| look.tile == tile.id)?.said.clone()?
    }

    fn code_layout(&self, tile: &BoardObject) -> Option<CodeLayout> {
        CodeLayout::new(tile, self.camera.screen_frame(tile.frame), self.camera.zoom())
    }

    /// The line at `at` of what `tile` shows, if it is a code tile.
    fn code_line(&self, tile: &BoardObject, at: [f64; 2]) -> Option<usize> {
        if tile.kind != Kind::Code || self.camera.zoom() < BODY_ZOOM {
            return None;
        }
        Some(self.code.row_at(&tile.id, self.code_layout(tile)?, at)?.0)
    }

    fn code_thing(&self, scene: &Scene, tile: &BoardObject, layout: CodeLayout, lines: RangeInclusive<usize>) -> Option<Thing> {
        let frame = self.code.frame_of(&tile.id, layout, &lines)?;
        Some(Thing::lines(self.code_mention(scene, tile, &lines), frame))
    }

    fn code_mention(&self, scene: &Scene, tile: &BoardObject, lines: &RangeInclusive<usize>) -> Mention {
        let symbol = mentions::symbol(tile.own_title().unwrap_or_default(), lines, |line| self.code.line(&tile.id, line));
        Mention::code(tile, &scene.root, lines, symbol)
    }

    fn change_mention(&self, tile: &BoardObject, (file, hunk): (usize, usize), lines: Option<Range<usize>>) -> Option<Mention> {
        let shown = self.changes.shown(&tile.id)?;
        let file = &shown.diff.files[file];
        Some(Mention::change(tile, &shown.model, file, &file.hunks[hunk], lines))
    }

    /// Mentions what the keyboard is on, or what is selected.
    pub(super) fn mention_current(&mut self, cx: &mut Context<Self>) {
        let asked = self.scene.as_ref().filter(|scene| !scene.closed).and_then(|scene| {
            let typing = self.terminals.typing().and_then(|id| scene.object(id));
            self.current_mention(scene, &typing.map_or_else(|| self.selection.objects(scene).collect(), |tile| vec![tile]))
        });
        match asked {
            Some(asked) => self.mention(asked, cx),
            None => {
                self.edits.notice = Some("Nothing to mention. Select a tile.".into());
                cx.notify();
            }
        }
    }

    /// What of `objects`, which are selected, the keyboard is on, or all of them.
    pub(super) fn current_mention(&self, scene: &Scene, objects: &[&BoardObject]) -> Option<Asked> {
        if let [tile] = objects
            && (self.terminals.typing() == Some(&tile.id) || paged(&tile.kind) && self.browsers.typing(Some(&tile.id)))
            && self.terminal_selected_text(&tile.id).is_none()
        {
            return Some(Asked::Tile { id: tile.id.clone(), at: None });
        }
        let thing = if let [object] = objects { self.current_thing(scene, object) } else { None };
        thing.or_else(|| mentions::of(objects)).map(|mention| Asked::Known(Rc::new(mention)))
    }

    /// What in `object`, which is selected, the keyboard is on.
    fn current_thing(&self, scene: &Scene, object: &BoardObject) -> Option<Mention> {
        match object.kind {
            Kind::Code => Some(self.code_mention(scene, object, &self.code_input.selected_lines(&object.id)?)),
            Kind::Terminal => Some(Mention::selected(object, &self.terminal_selected_text(&object.id)?)),
            Kind::Note => {
                let editor = self.edits.texts.typing(&object.id)?;
                let markdown = editor.draft().0;
                let lines = NoteLines::new(markdown, heads_table);
                Some(Mention::note(object, markdown, &lines, &lines.place(editor.line())?))
            }
            Kind::Diagram => Some(Mention::node(object, self.picked_code()?.1, None)),
            Kind::Changes => {
                let shown = self.changes.shown(&object.id)?.number;
                let (hunk, lines) = match self.review.picked_in(&object.id, shown) {
                    Some((hunk, lines)) => (hunk, Some(lines)),
                    None => (self.changes.current(&object.id).and_then(|(file, hunk)| Some((file, hunk?)))?, None),
                };
                self.change_mention(object, hunk, lines)
            }
            Kind::Group => mentions::group(scene, object),
            _ if drawing(&object.kind) => Some(mentions::drawing(scene, object, &self.selection).0),
            _ => None,
        }
    }
}

/// The frame around `frames`.
fn around(frames: impl Iterator<Item = Frame>) -> Option<Frame> {
    frames.reduce(|a, b| {
        let (x, y) = (a.x.min(b.x), a.y.min(b.y));
        Frame { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::viewer::tests::with_keyboard_board;
    use gpui::point;
    use serde_json::json;

    const CTRL_ALT: Modifiers = Modifiers { control: true, alt: true, shift: false, platform: false, function: false };
    const HYPER: Modifiers = Modifiers { platform: true, ..CTRL_ALT };
    const HYPER_SHIFT: Modifiers = Modifiers { shift: true, ..HYPER };

    fn note(id: &str, x: f64, y: f64) -> Value {
        json!({
            "id": id, "type": "note", "rev": 1, "z": 1, "frame": {"x": x, "y": y, "w": 300, "h": 200},
            "props": {"markdown": "# Plan\n\nFirst thing\n\n- one\n- two\n"},
        })
    }

    fn tap(viewer: &mut Viewer, modifiers: Modifiers, at: [f64; 2], window: &mut Window, cx: &mut Context<Viewer>) -> bool {
        let position = point(pixels(at[0]), pixels(at[1]));
        viewer.point_move(&MouseMoveEvent { position, pressed_button: None, modifiers }, window, cx);
        let press = MouseDownEvent { button: MouseButton::Left, position, modifiers, click_count: 1, first_mouse: false };
        viewer.point_press(&press, window, cx) && viewer.point_release(at, window, cx)
    }

    #[test]
    fn a_click_with_the_chord_mentions_the_block_under_it_and_the_next_one_takes_it_out() {
        with_keyboard_board(json!([note("obj_a", 100., 100.)]), |cx, handle| {
            let any: gpui::AnyWindowHandle = handle.into();
            any.update(cx, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
            handle.update(cx, |viewer, window, cx| {
                // The first place in the note that has a paragraph under it.
                let at = (100..300).map(|y| [200., f64::from(y)])
                    .find(|&at| viewer.thing_at(at).is_some_and(|thing| thing.mention.target["block"] == "paragraph")).unwrap();
                assert!(!tap(viewer, Modifiers::default(), at, window, cx), "a plain click points at nothing");
                assert!(!tap(viewer, Modifiers { platform: true, ..Modifiers::default() }, at, window, cx));
                assert!(!tap(viewer, Modifiers { shift: true, ..CTRL_ALT }, at, window, cx));
                for modifiers in [CTRL_ALT, HYPER, HYPER_SHIFT] {
                    assert!(tap(viewer, modifiers, at, window, cx));
                    assert_eq!(viewer.point.thing.as_ref().unwrap().mention.target["lines"], json!({"start": 3, "end": 3}));
                    assert!(viewer.has_mentions() && viewer.selection.single().is_none() && viewer.edits.texts.typing("obj_a").is_none());
                    assert!(viewer.point_key("escape", cx) && viewer.point.thing.is_none(), "Escape ends the outline");
                    assert!(!viewer.point_key("escape", cx), "and the next one is for the board");
                    assert!(tap(viewer, modifiers, at, window, cx));
                    assert!(!viewer.has_mentions());
                    viewer.point_keys(Modifiers::default(), cx);
                    assert!(viewer.point.thing.is_none());
                }

                let position = point(pixels(at[0]), pixels(at[1]));
                viewer.focus_composer(window, cx);
                assert!(viewer.point_move(&MouseMoveEvent { position, pressed_button: None, modifiers: HYPER }, window, cx));
                viewer.point_keys(HYPER_SHIFT, cx);
                assert!(viewer.point.thing.is_some(), "adding Shift keeps the same outline");
                assert!(viewer.point_press(&MouseDownEvent {
                    button: MouseButton::Left, position, modifiers: HYPER_SHIFT, click_count: 1, first_mouse: false,
                }, window, cx));
                viewer.point_keys(Modifiers::default(), cx);
                assert!(viewer.point_release(at, window, cx), "releasing Hyper does not cancel the pick");
                assert!(viewer.has_mentions() && viewer.point.thing.is_none() && viewer.composer.focused());
            }).unwrap();
        });
    }
}
