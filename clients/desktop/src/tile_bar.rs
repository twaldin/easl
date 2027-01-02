//! The tile bar: one tick per tile in reading order, which steps through the board like slides.
use super::composer::Dock;
use super::shortcuts_config::Action;
use super::style::{floating, floating_bar, icon_button};
use super::{Viewer, app_menu, attention, get_around::is_tile, icons, nav_history, pixels, terminal_view::{self, ChromeScroll, ScrollChrome}};
use crate::palette::{ACCENT, HAIRLINE, HIGHLIGHT, INK, MUTED, rgb};
use crate::settings;
use easl_desktop::{BoardObject, Kind, Scene};
use gpui::{
    Bounds, Canvas, Context, Corners, Div, HitboxBehavior, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point,
    ScrollDelta, ScrollEvent, SharedString, TouchPhase, Window, canvas, div, fill, point, prelude::*, px, size,
};
use std::{collections::HashMap, rc::Rc, time::{Duration, Instant}};

/// Of the bar, and between it and what is below it: the prompt bar, or else the footer. At chrome text 100%.
const HEIGHT: f32 = 34.;
const OVER_PROMPT: f32 = 8.;
const OVER_FOOTER: f32 = 12.;
const STRIP: f32 = 24.;
/// The card over a hovered tick: its picture, and the space around what is in it.
const PICTURE: [f32; 2] = [240., 150.];
const PADDING: f32 = 8.;
/// What a trackpad scrolls for one step.
const STEP_PIXELS: f32 = 30.;

/// Steps by scrolling that are this close together are one Back.
const RUN: Duration = Duration::from_secs(1);

/// What initiated a step through the tile bar, so independent wheel bursts and held keys keep
/// separate Back stops while real held repeats still combine into one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StepOrigin {
    Click,
    Wheel,
    KeyPress,
    KeyRepeat,
}

enum Run {
    Wheel { at: Instant, tile: SharedString },
    Key { tile: SharedString },
}

/// What the tile bar remembers of the pointer and of the last draw.
#[derive(Default)]
pub(super) struct TileBar {
    /// The tile of each tick, as they were last drawn: what a click, a hover, or a step is about.
    drawn: Rc<[SharedString]>,
    hover: Option<Hover>,
    /// A click or a scroll step hid the preview until another tick is hovered.
    quiet: bool,
    /// Of a step, what was scrolled so far.
    scrolled: f32,
    /// A trackpad's fingers have lifted, so what it still scrolls is momentum.
    lifted: bool,
    /// The active wheel burst or held-key run, and the tile it last landed on.
    run: Option<Run>,
    /// When a key last went to a tile or a zoom level.
    keyed: Option<Instant>,
}

impl TileBar {
    /// Ends an active held-key run once its key is released or loses ownership.
    pub(super) fn end_key_run(&mut self) {
        if matches!(self.run, Some(Run::Key { .. })) {
            self.run = None;
        }
    }
}

/// The tick under the pointer.
#[derive(PartialEq)]
struct Hover {
    id: SharedString,
    /// The tick's center and the bar's top, in the window.
    at: Point<Pixels>,
}

impl TileBar {
    /// How many tiles a scroll of `delta` steps on: a wheel's notch or a trackpad's 30 px are one,
    /// down or right forward.
    fn steps(&mut self, delta: ScrollDelta, phase: Option<TouchPhase>) -> i64 {
        match phase {
            Some(TouchPhase::Started) => (self.scrolled, self.lifted) = (0., false),
            Some(TouchPhase::Cancelled) => {
                self.scrolled = 0.;
                return 0;
            }
            _ => {}
        }
        let (moved, unit) = match delta {
            ScrollDelta::Lines(delta) => (delta, 3. / terminal_view::NOTCH_LINES),
            ScrollDelta::Pixels(delta) => {
                if self.lifted && phase.is_some() {
                    return 0;
                }
                self.lifted |= phase == Some(TouchPhase::Ended);
                (delta.map(f32::from), STEP_PIXELS)
            }
        };
        if !(moved.x.is_finite() && moved.y.is_finite()) {
            return 0;
        }
        let along = -if moved.x.abs() > moved.y.abs() { moved.x } else { moved.y };
        if along == 0. {
            return 0;
        }
        // AppKit speeds a wheel up, so there any turn of it is one step.
        if cfg!(target_os = "macos") && matches!(delta, ScrollDelta::Lines(_)) {
            self.scrolled = 0.;
            return along.signum() as i64;
        }
        if along * self.scrolled < 0. {
            self.scrolled = 0.;
        }
        self.scrolled += along / unit;
        // Thirds of a step add up to a little less than one.
        let steps = (self.scrolled + 1e-4_f32.copysign(self.scrolled)).trunc();
        self.scrolled -= steps;
        steps as i64
    }
}

/// The tile `steps` on from `current` of `count`, going round past either end. With none current,
/// forward starts at the first and back at the last.
fn after(current: Option<usize>, steps: i64, count: usize) -> Option<usize> {
    let count = i64::try_from(count).ok().filter(|&count| count > 0)?;
    let from = current.map_or(if steps > 0 { -1 } else { count }, |current| current as i64);
    // Without the whole rounds, as the sum with any number of steps may not fit.
    Some((from + steps % count).rem_euclid(count) as usize)
}

struct Tick<'a> {
    id: &'a str,
    /// What the tile has to say, or none.
    color: Option<u32>,
    /// The first tile of another section than the one before it.
    breaks: bool,
}

/// The tiles of the board, or of the entered `group`, in the bar's order: on the whole board each
/// group's, then the rest. A tile of several groups is in the first that lists it.
fn ticks<'a>(scene: &'a Scene, group: Option<&BoardObject>) -> Vec<Tick<'a>> {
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
    let reason = attention::reasons(scene);
    let mut before = tiles.first().map(|&(section, _)| section);
    tiles.into_iter().map(|(section, object)| Tick {
        id: &object.id,
        color: reason(object).map(attention::Reason::color)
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
struct Layout {
    centers: Vec<f64>,
    dividers: Vec<f64>,
    /// From one tick to the next in a section.
    pitch: f64,
}

/// The width of a strip with room to spare, at chrome text size `scale`.
fn strip_width(breaks: impl Iterator<Item = bool>, scale: f64) -> f64 {
    breaks.map(|breaks| if breaks { PITCH + DIVIDER } else { PITCH }).sum::<f64>() * scale
}

/// `ticks` along `width`, closer together than [`strip_width`] when it is less than that.
fn layout(breaks: impl ExactSizeIterator<Item = bool> + Clone, width: f64, scale: f64) -> Layout {
    let dividers = breaks.clone().filter(|&breaks| breaks).count();
    let close = (width / strip_width(breaks.clone(), scale)).min(1.) * scale;
    let gap = DIVIDER * close;
    let pitch = if breaks.len() == 0 { 0. } else { PITCH * close };
    let mut layout = Layout { centers: Vec::with_capacity(breaks.len()), dividers: Vec::with_capacity(dividers), pitch };
    let mut x = 0.;
    for breaks in breaks {
        if breaks {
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
    fn nearest(&self, x: f64) -> Option<usize> {
        let after = self.centers.partition_point(|&center| center < x);
        [after.checked_sub(1), Some(after).filter(|&index| index < self.centers.len())]
            .into_iter()
            .flatten()
            .min_by(|&a, &b| (self.centers[a] - x).abs().total_cmp(&(self.centers[b] - x).abs()))
    }
}

impl Viewer {
    /// Whether `scene`, or else the board that is shown, has the bar over it.
    fn tile_bar_over(&self, scene: Option<&Scene>) -> bool {
        settings::get().tile_bar && !self.hide_board_chrome && self.picture.is_none()
            && scene.or(self.scene.as_ref()).is_some_and(|scene| {
                self.active_group(scene).is_some() || scene.on_board().any(is_tile)
            })
    }

    /// What the tile bar and the space under it take of the board, also of one that is about to open.
    pub(super) fn tile_bar_height(&self, scene: Option<&Scene>, attached: bool) -> f64 {
        if !self.tile_bar_over(scene) {
            return 0.;
        }
        let below = if attached { OVER_PROMPT } else { OVER_FOOTER };
        f64::from(self.chrome_text().px(HEIGHT + below))
    }

    /// At the bottom the bars share a dock; a top Prompt leaves the tile bar at the bottom.
    pub(super) fn prompt_and_tile_bars(
        &mut self, footer: f64, beside: [f32; 2], viewport: super::Frame, cx: &Context<Self>,
    ) -> Option<Div> {
        let chrome = self.chrome_text();
        let prompt = self.composer_visible();
        let top = prompt.then(|| self.top_prompt(None, viewport)).flatten();
        let bar = self.tile_bar(cx).map(|bar| {
            let below = chrome.px(if prompt && top.is_none() { OVER_PROMPT } else { OVER_FOOTER });
            div().px_3().pb(below).flex().justify_center().child(bar)
        });
        if bar.is_none() && !self.tile_bar.drawn.is_empty() {
            (self.tile_bar.drawn, self.tile_bar.hover) = Default::default();
        }
        if prompt && top.is_none() {
            return Some(self.composer.render(self, beside, pixels(viewport.h), Dock::Bottom { footer, bar }, cx));
        }
        let [left, right] = beside;
        let bar = bar.map(|bar| div().absolute().bottom(pixels(footer)).left(px(left)).right(px(right)).child(bar));
        if let Some(top) = top {
            let room = viewport.y + viewport.h - top - self.tile_bar_height(None, false);
            let prompt = self.composer.render(self, beside, pixels(room.max(0.)), Dock::Top(top), cx);
            return Some(div().absolute().inset_0().children(bar).child(prompt));
        }
        bar
    }

    fn tile_bar(&mut self, cx: &Context<Self>) -> Option<Div> {
        if !self.tile_bar_over(None) {
            return None;
        }
        let scene = self.scene.as_ref()?;
        let chrome = self.chrome_text();
        let group = self.active_group(scene);
        let tiles = ticks(scene, group);
        if !self.tile_bar.drawn.iter().map(|id| &**id).eq(tiles.iter().map(|tick| tick.id)) {
            self.tile_bar.drawn = tiles.iter().map(|tick| SharedString::from(tick.id.to_owned())).collect();
        }
        let current = self.current_tick();
        let hovered = self.tile_bar.hover.as_ref().and_then(|hover| tiles.iter().position(|tick| *tick.id == *hover.id));
        let total = if tiles.len() == 1 { "1 tile".to_owned() } else { format!("{} tiles", tiles.len()) };
        // The count keeps the width of its longest text, so stepping does not move the ticks.
        let digits = "0".repeat(tiles.len().to_string().len());
        let held = [total.clone(), format!("{digits}/{digits}")];
        let shown = current.map_or(total, |current| format!("{}/{}", current + 1, tiles.len()));
        let scale = f32::from(chrome.px(1.));
        let width = strip_width(tiles.iter().map(|tick| tick.breaks), f64::from(scale));
        let marks = tiles.iter().map(|tick| (tick.color, tick.breaks)).collect();
        let strip = strip(self.tile_bar.drawn.clone(), marks, [current, hovered], self.tile_bar.hover.is_some(), scale, cx)
            .h(chrome.px(STRIP)).w(pixels(width)).min_w_0();
        let button = |id, icon, does: &'static str, steps| {
            self.bar_tip(icon_button(id, icon, false, 24., chrome), does, None)
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    viewer.step_tile_bar(steps, StepOrigin::Click, window, cx);
                }))
        };
        let leave = group.map(|group| {
            let title = Some(group.title()).filter(|title| !title.is_empty()).unwrap_or("Group");
            let key = self.shortcuts.display(Action::ExitGroup).map(SharedString::from);
            let leave = div().id("tile-bar-group").flex_none().max_w(chrome.px(180.)).h(chrome.px(24.)).px_1()
                .flex().items_center().gap_1().rounded(super::style::control()).cursor_pointer()
                .hover(|leave| leave.bg(rgb(HIGHLIGHT))).mr(chrome.px(-2.))
                .child(div().min_w_0().truncate().child(SharedString::from(title.to_owned())))
                .child(icons::CLOSE.draw(chrome.px(12.), MUTED));
            self.bar_tip(leave, "Leave group", key)
                .on_mouse_down(MouseButton::Left, cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    viewer.menu_invoke(&app_menu::Invoke(Action::ExitGroup), window, cx);
                }))
        });
        let count = div().flex_none().flex().flex_col().items_end().text_color(rgb(MUTED))
            .children(held.map(|held| div().h_0().overflow_hidden().child(held)))
            .child(shown);
        Some(floating_bar(div()).h(chrome.px(HEIGHT)).max_w(chrome.px(760.)).min_w_0().px(chrome.px(8.))
            .flex().items_center().gap(chrome.px(6.)).text_size(chrome.px(12.))
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            // One that began on the canvas goes on to the window, which scrolls what it began over.
            .on_scroll(cx.listener(|viewer, event: &ScrollEvent, window, cx| {
                if viewer.scroll_chrome(event, Some(ScrollChrome::TileBar), window, cx) != ChromeScroll::Pass {
                    cx.stop_propagation();
                }
            }))
            .children(leave)
            .child(button("tile-bar-previous", icons::LEFT, "Previous tile", -1))
            .child(strip)
            .child(button("tile-bar-next", icons::RIGHT, "Next tile", 1))
            .child(count))
    }

    /// Resolves chrome ownership before the canvas and steps only for a tile-bar scroll.
    pub(super) fn scroll_chrome(
        &mut self, event: &ScrollEvent, over: Option<ScrollChrome>, window: &mut Window, cx: &mut Context<Self>,
    ) -> ChromeScroll {
        if self.dialogs().into_iter().any(|open| open) || self.wheel_still_zooms(event, cx) {
            return ChromeScroll::Pass;
        }
        let phase = terminal_view::scroll_phase(event);
        let outcome = self.terminals.scroll_chrome(event, phase, over, &self.browsers);
        if outcome == ChromeScroll::Owned(ScrollChrome::TileBar) {
            let steps = self.tile_bar.steps(event.delta, phase);
            if steps != 0 {
                self.step_tile_bar(steps, StepOrigin::Wheel, window, cx);
            }
        }
        outcome
    }

    fn current_tick(&self) -> Option<usize> {
        let selected = self.selection.single()?;
        self.tile_bar.drawn.iter().position(|id| **id == *selected)
    }

    /// The id of the tile at `pick` of the live scene's ticks and whether it is current.
    fn picked_tile(&self, pick: impl FnOnce(Option<usize>, usize) -> Option<usize>) -> Option<(SharedString, bool)> {
        let scene = self.scene.as_ref()?;
        let tiles = ticks(scene, self.active_group(scene));
        let current = self.selection.single().and_then(|selected| tiles.iter().position(|tick| tick.id == selected));
        let picked = pick(current, tiles.len())?;
        Some((SharedString::from(tiles.get(picked)?.id.to_owned()), current == Some(picked)))
    }

    /// Goes `steps` tiles on. Wheel bursts close together and held key repeats each share one Back;
    /// a wheel or key-repeat step that wraps back to the current tile does nothing.
    pub(super) fn step_tile_bar(&mut self, steps: i64, origin: StepOrigin, window: &mut Window, cx: &mut Context<Self>) {
        let picked = if matches!(origin, StepOrigin::Click | StepOrigin::Wheel) && !self.tile_bar.drawn.is_empty() {
            let current = self.current_tick();
            after(current, steps, self.tile_bar.drawn.len())
                .map(|next| (self.tile_bar.drawn[next].clone(), current == Some(next)))
        } else {
            self.picked_tile(|current, count| after(current, steps, count))
        };
        let Some((id, stays)) = picked else { return };
        if !(matches!(origin, StepOrigin::Wheel | StepOrigin::KeyRepeat) && stays) {
            self.go_to_tick(id, origin, window, cx);
        }
    }

    /// Does what a key asks that goes through the tiles or the zoom levels. A `held` one goes on as
    /// fast as the settings say, and its steps are one Back.
    pub(super) fn step_key(&mut self, action: Action, held: bool, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        if held && !settings::get().tile_key_repeat.every()
            .is_some_and(|every| self.tile_bar.keyed.is_none_or(|last| now.duration_since(last) >= every))
        {
            return;
        }
        self.tile_bar.keyed = Some(now);
        let origin = if held { StepOrigin::KeyRepeat } else { StepOrigin::KeyPress };
        match action {
            Action::PreviousTile => self.step_tile_bar(-1, origin, window, cx),
            Action::NextTile => self.step_tile_bar(1, origin, window, cx),
            _ => self.app_action(action, window, cx),
        }
    }

    /// Shows all of the tile `id`, at 100% if there is room, and leaves the keys to the board.
    fn go_to_tick(&mut self, id: SharedString, origin: StepOrigin, window: &mut Window, cx: &mut Context<Self>) {
        if origin != StepOrigin::Wheel {
            self.dismiss_browser_address(window, cx);
        }
        // A page can ask in its tile, which a step would take out of view, and the pointer can hold something.
        if self.dialogs().into_iter().any(|open| open) || self.drag.is_some() || self.middle.is_some()
            || self.edits.preview().is_some() || self.terminals.pointer_active() || self.browsers.dragging()
            || self.code_input.dragging() || self.review.dragging() || self.zoom_clamp.is_some()
            || self.questions.picked.as_ref().is_some_and(|picked| picked.held())
            || self.bar.as_ref().is_some_and(|bar| bar.held())
        {
            return;
        }
        let Some(scene) = self.scene.as_ref().filter(|scene| !scene.closed) else { return };
        let Some(frame) = scene.object(&id).filter(|object| is_tile(object)).and_then(BoardObject::drawable_frame) else { return };
        // A step before the last slide ended starts where that one goes.
        if let Some(glide) = self.glide.take() {
            glide.finish(&mut self.camera);
        }
        let viewport = self.viewport(window);
        let clear = self.clear_of_chrome(viewport);
        let mut destination = self.camera;
        destination.fit(frame, clear);
        if origin != StepOrigin::Wheel {
            self.terminals.cancel_scroll_for_go_to(&self.browsers);
        }
        self.glide = nav_history::Glide::new(self.camera, destination, clear);
        let joined = match (origin, &self.tile_bar.run) {
            (StepOrigin::Wheel, Some(Run::Wheel { at, tile })) if at.elapsed() < RUN => {
                self.navigation.extend(&mut self.camera, &mut self.selection, destination, &id, tile)
            }
            (StepOrigin::KeyRepeat, Some(Run::Key { tile })) => {
                self.navigation.extend(&mut self.camera, &mut self.selection, destination, &id, tile)
            }
            _ => false,
        };
        if !joined {
            self.navigation.jump(&mut self.camera, &mut self.selection, destination, &id, true);
        }
        self.tile_bar.run = match origin {
            StepOrigin::Click => None,
            StepOrigin::Wheel => Some(Run::Wheel { at: Instant::now(), tile: id }),
            StepOrigin::KeyPress | StepOrigin::KeyRepeat => Some(Run::Key { tile: id }),
        };
        // It would cover the tile gone to.
        self.tile_bar.quiet = true;
        self.reconcile_group_selection();
        self.leave_tile(window, cx);
        self.set_drawer(false);
        self.link_notice = None;
        self.acknowledge_selection(false, cx);
        cx.notify();
    }

    /// The pointer is on the tick `over`, or on none.
    fn hover_tick(&mut self, over: Option<Hover>, cx: &mut Context<Self>) {
        let bar = &mut self.tile_bar;
        if bar.hover == over {
            return;
        }
        bar.quiet &= bar.hover.as_ref().map(|tick| &tick.id) == over.as_ref().map(|tick| &tick.id);
        bar.hover = over;
        cx.notify();
    }

    /// The card above the bar that says what the hovered tick is. It takes no clicks.
    pub(super) fn tile_preview(&mut self, window: &Window) -> Option<Div> {
        let hover = self.tile_bar.hover.as_ref().filter(|_| !self.tile_bar.quiet)?;
        if !window.is_window_hovered() || self.dialogs().into_iter().any(|open| open) {
            return None;
        }
        let scene = self.scene.as_ref()?;
        let object = scene.object(&hover.id)?;
        let title = self.file_titles.title(&self.code, object).or_else(|| self.terminals.name(object))
            .unwrap_or_else(|| object.title());
        let kind = object.kind.name();
        let state = match attention::reason(scene, object) {
            Some(attention::Reason::Blocked) => Some("Needs you"),
            Some(attention::Reason::Ask) => Some("Open ask"),
            Some(attention::Reason::Marked) => Some("Marked"),
            Some(attention::Reason::Done) => Some("Done"),
            None => object.terminal_lifecycle(),
        };
        let detail = match state {
            Some(state) => {
                let mut state = state.to_owned();
                // A host can send any text as a state.
                if let Some(first) = state.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                format!("{kind} · {state}")
            }
            None if title == kind => String::new(),
            None => kind.to_owned(),
        };
        let chrome = self.chrome_text();
        let title = SharedString::from(title.lines().next().unwrap_or_default().to_owned());
        let frame = object.frame;
        let (top, x) = (hover.at.y, hover.at.x);
        let picture = self.miniatures.stand_in(object).map(|shot| {
            let [w, h] = PICTURE.map(|side| chrome.px(side));
            canvas(|_, _, _| {}, move |bounds, (), window, _| {
                // The whole tile, as large as it fits.
                let fit = (f64::from(bounds.size.width) / frame.w).min(f64::from(bounds.size.height) / frame.h);
                let shown = size(pixels(frame.w * fit), pixels(frame.h * fit));
                let whole = Bounds::centered_at(bounds.center(), shown);
                // A picture can be a pixel or two larger than its tile, blank past it: the board's tile edge hides
                // that, and here the tile's part alone is shown.
                let image = shot.image.size(shot.level).map(|side| f64::from(side.0));
                let scale = (image.width / frame.w).min(image.height / frame.h);
                let [across, down] = [(image.width, frame.w), (image.height, frame.h)]
                    .map(|(all, side)| (all / (side * scale).floor().max(1.)) as f32);
                let all = size(whole.size.width * across, whole.size.height * down);
                let _ = window.paint_image(whole, Bounds::new(whole.origin, all), Corners::default(), shot.image, shot.level, false);
            }).w(w).h(h)
        });
        let margin = chrome.px(PADDING);
        let width = chrome.px(PICTURE[0] + 2. * PADDING) + px(2.);
        let window_size = window.viewport_size();
        let left = (x - width / 2.).min(window_size.width - width - margin).max(margin);
        let line = |text: SharedString| div().h(chrome.px(16.)).line_height(chrome.px(16.)).truncate().child(text);
        Some(floating(div()).absolute().left(left).bottom(window_size.height - top + margin)
            .w(width).p(margin).flex().flex_col().border_color(rgb(HAIRLINE))
            .children(picture.map(|picture| div().pb(margin).child(picture)))
            .child(line(title).text_size(chrome.px(12.)))
            .child(line(detail.into()).text_size(chrome.px(11.)).text_color(rgb(MUTED))))
    }
}

/// The ticks, one canvas for all of them: each its tile, its color, and whether it starts a section.
fn strip(
    ids: Rc<[SharedString]>, marks: Vec<(Option<u32>, bool)>, raised: [Option<usize>; 2], hovered: bool, scale: f32,
    cx: &Context<Viewer>,
) -> Canvas<gpui::Hitbox> {
    let viewer = cx.entity().downgrade();
    canvas(|bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal), move |bounds, hitbox, window, cx| {
        let strip = Rc::new(layout(marks.iter().map(|&(_, breaks)| breaks), f64::from(bounds.size.width), f64::from(scale)));
        let device = window.scale_factor();
        let snap = move |x: Pixels| px((f32::from(x) * device).round() / device);
        let middle = bounds.center().y;
        let centered = |x: f64, width: Pixels, height: Pixels| {
            let left = snap(bounds.left() + pixels(x) - width / 2.);
            Bounds::new(point(left, middle - height / 2.), size(width, height))
        };
        for &x in &strip.dividers {
            window.paint_quad(fill(centered(x, px(1.), px(14. * scale)), rgb(HAIRLINE)));
        }
        let width = snap(px((strip.pitch as f32 * 0.4).clamp(scale, 3. * scale))).max(px(1. / device));
        for (index, (&(color, _), &x)) in marks.iter().zip(&strip.centers).enumerate() {
            let up = raised.contains(&Some(index));
            let height = px(if up { 18. } else { 10. } * scale);
            let shade = if up { INK } else { color.unwrap_or(MUTED) };
            window.paint_quad(fill(centered(x, width, height), rgb(shade)).corner_radii(width / 2.));
            // A raised tick is ink, so a dot under it keeps its color.
            if let Some(color) = color.filter(|_| up) {
                let dot = px(3. * scale);
                let left = snap(bounds.left() + pixels(x) - dot / 2.);
                let place = Bounds::new(point(left, bounds.bottom() - dot), size(dot, dot));
                window.paint_quad(fill(place, rgb(color)).corner_radii(dot / 2.));
            }
        }
        // The bar's top is this far above the strip.
        let above = px((HEIGHT - STRIP) / 2. * scale);
        let tick_at = {
            let strip = strip.clone();
            move |x: Pixels| {
                let index = strip.nearest(f64::from(x - bounds.left()))?;
                let at = point(bounds.left() + pixels(strip.centers[index]), bounds.top() - above);
                Some(Hover { id: ids[index].clone(), at })
            }
        };
        if hovered {
            // This draw can have put another tick under a pointer that rests.
            let (rests, over, at) = (viewer.clone(), hitbox.clone(), tick_at.clone());
            window.defer(cx, move |window, cx| {
                let pointer = window.mouse_position();
                let tick = over.is_hovered_at(pointer, window).then(|| at(pointer.x)).flatten();
                let _ = rests.update(cx, |viewer, cx| viewer.hover_tick(tick, cx));
            });
        }
        let (moved, over, at) = (viewer.clone(), hitbox.clone(), tick_at.clone());
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase.bubble() {
                let tick = over.is_hovered(window).then(|| at(event.position.x)).flatten();
                let _ = moved.update(cx, |viewer, cx| viewer.hover_tick(tick, cx));
            }
        });
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase.bubble() && event.button == MouseButton::Left && hitbox.is_hovered(window)
                && let Some(tick) = tick_at(event.position.x)
            {
                cx.stop_propagation();
                let _ = viewer.update(cx, |viewer, cx| viewer.go_to_tick(tick.id, StepOrigin::Click, window, cx));
            }
        });
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use super::super::{
        nav_history::Step,
        tests::{dispatch, draw, keyboard_scene, press_viewer_key, tile_bar_middle, with_keyboard_board, with_tile_bar},
    };
    #[cfg(target_os = "linux")]
    use gpui::{App, Modifiers, PlatformInput, ScrollSource, WindowHandle};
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

    #[test]
    fn ticks_stand_apart_with_room_and_close_up_without() {
        let lay = |width| layout([false, false, true].into_iter(), width, 1.);
        let roomy = lay(38.);
        assert_eq!((roomy.centers.as_slice(), roomy.dividers.as_slice()), (&[5., 15., 33.][..], &[24.][..]));
        assert_eq!(lay(100.).centers, roomy.centers);
        let tight = lay(19.);
        assert_eq!((tight.centers.as_slice(), tight.dividers.as_slice(), tight.pitch), (&[2.5, 7.5, 16.5][..], &[12.][..], 5.));
    }

    #[test]
    fn the_pointer_takes_the_nearest_tick() {
        let strip = layout([false, false, true].into_iter(), 38., 1.);
        let near = |x| strip.nearest(x);
        assert_eq!([near(-4.), near(9.), near(11.), near(23.), near(25.), near(90.)], [Some(0), Some(0), Some(1), Some(1), Some(2), Some(2)]);
        assert_eq!(layout([].into_iter(), 38., 1.).nearest(1.), None);
    }

    #[test]
    fn steps_wrap_from_either_end() {
        assert_eq!([after(None, 1, 5), after(None, -1, 5), after(None, 3, 5)], [Some(0), Some(4), Some(2)]);
        assert_eq!([after(Some(4), 1, 5), after(Some(0), -1, 5), after(Some(1), 11, 5), after(Some(1), -7, 5)], [Some(0), Some(4), Some(2), Some(4)]);
        assert_eq!(after(None, 1, 0), None);
        assert_eq!([after(Some(4), i64::MAX, 5), after(Some(0), i64::MIN, 5)], [Some(1), Some(2)]);
    }

    #[test]
    fn a_scroll_that_no_device_can_mean_leaves_the_next_one_as_it_is() {
        let mut bar = TileBar::default();
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!([bar.steps(dragged(0., bad), None), bar.steps(dragged(bad, -30.), None)], [0, 0]);
            assert_eq!(bar.steps(ScrollDelta::Lines(point(bad, 0.)), None), 0);
            assert_eq!(bar.steps(dragged(0., -30.), None), 1, "after {bad}");
        }
        for huge in [f32::MAX, f32::MIN] {
            let steps = bar.steps(dragged(0., huge), None);
            assert_eq!(steps.signum(), if huge > 0. { -1 } else { 1 });
            assert!(after(Some(3), steps, 5).is_some_and(|tile| tile < 5));
            assert_eq!(bar.steps(dragged(0., -30.), None), 1, "after {huge}");
        }
    }

    /// A notch of a wheel, down.
    fn notch() -> ScrollDelta {
        ScrollDelta::Lines(point(0., -3. / terminal_view::NOTCH_LINES))
    }

    fn dragged(x: f32, y: f32) -> ScrollDelta {
        ScrollDelta::Pixels(point(px(x), px(y)))
    }

    #[test]
    fn a_notch_of_the_wheel_is_a_step_down_or_right_forward() {
        let mut bar = TileBar::default();
        assert_eq!([bar.steps(notch(), None), bar.steps(notch(), None)], [1, 1]);
        assert_eq!(bar.steps(ScrollDelta::Lines(point(0., 3. / terminal_view::NOTCH_LINES)), None), -1);
        assert_eq!(bar.steps(ScrollDelta::Lines(point(-3. / terminal_view::NOTCH_LINES, 0.5)), None), 1);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_fine_wheel_steps_once_for_a_whole_notch() {
        let mut bar = TileBar::default();
        let third = ScrollDelta::Lines(point(0., -1.));
        assert_eq!([0; 4].map(|_| bar.steps(third, None)), [0, 0, 1, 0]);
        // Several notches in one event.
        assert_eq!(bar.steps(ScrollDelta::Lines(point(0., -9.)), None), 3);
    }

    #[test]
    fn a_trackpad_steps_each_thirty_pixels_and_turning_back_starts_over() {
        let mut bar = TileBar::default();
        assert_eq!([bar.steps(dragged(0., -20.), None), bar.steps(dragged(0., -20.), None), bar.steps(dragged(0., -20.), None)], [0, 1, 1]);
        assert_eq!([bar.steps(dragged(0., -29.), None), bar.steps(dragged(0., 20.), None), bar.steps(dragged(0., 10.), None)], [0, 0, -1]);
        assert_eq!(bar.steps(dragged(-70., 5.), None), 2);
    }

    #[test]
    fn momentum_after_the_fingers_lift_does_not_step() {
        let mut bar = TileBar::default();
        let moved = Some(TouchPhase::Moved);
        assert_eq!(bar.steps(dragged(0., -20.), Some(TouchPhase::Started)), 0);
        assert_eq!(bar.steps(dragged(0., -10.), Some(TouchPhase::Ended)), 1);
        assert_eq!([bar.steps(dragged(0., -90.), moved), bar.steps(dragged(0., -90.), moved)], [0, 0]);
        // A wheel, or pixels of a device that has no phases, still steps.
        assert_eq!(bar.steps(notch(), None), 1);
        assert_eq!(bar.steps(dragged(0., -30.), None), 1);
        assert_eq!(bar.steps(dragged(0., -30.), Some(TouchPhase::Started)), 1);
        assert_eq!(bar.steps(dragged(0., -30.), moved), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_run_of_scroll_steps_is_one_back_while_two_clicks_are_two() {
        if !with_tile_bar("viewer::tile_bar::tests::a_run_of_scroll_steps_is_one_back_while_two_clicks_are_two") { return }
        with_keyboard_board(row([0, 1, 2, 3, 4]), |cx, handle| {
            draw(cx, handle);
            handle.update(cx, |viewer, window, cx| {
                let selected = |viewer: &Viewer| viewer.selection.single().map(str::to_owned);
                for _ in 0..3 {
                    viewer.step_tile_bar(1, StepOrigin::Wheel, window, cx);
                }
                assert_eq!(selected(viewer).as_deref(), Some("obj_2"));
                viewer.navigate(Step::Back, window, cx);
                assert_eq!(selected(viewer), None);
                assert!(!viewer.navigation.can_step(Step::Back));

                for id in ["obj_1", "obj_3"] {
                    viewer.go_to_tick(id.into(), StepOrigin::Click, window, cx);
                }
                viewer.navigate(Step::Back, window, cx);
                assert_eq!(selected(viewer).as_deref(), Some("obj_1"));
                viewer.navigate(Step::Back, window, cx);
                assert_eq!(selected(viewer), None);

                // A scroll after a click starts a Back of its own.
                viewer.go_to_tick("obj_1".into(), StepOrigin::Click, window, cx);
                viewer.step_tile_bar(1, StepOrigin::Wheel, window, cx);
                viewer.step_tile_bar(1, StepOrigin::Wheel, window, cx);
                viewer.navigate(Step::Back, window, cx);
                assert_eq!(selected(viewer).as_deref(), Some("obj_1"));
            }).unwrap();
        });
    }

    /// Five tiles in a row, in this order.
    #[cfg(target_os = "linux")]
    fn row(order: [usize; 5]) -> Value {
        order.into_iter().enumerate().map(|(at, id)| tile(&format!("obj_{id}"), at as f64 * 700., 0., 400.)).collect()
    }

    /// A scroll by a wheel, or by fingers in a `phase`.
    #[cfg(target_os = "linux")]
    fn scroll(cx: &mut App, handle: WindowHandle<Viewer>, position: Point<Pixels>, delta: ScrollDelta, phase: Option<TouchPhase>) {
        dispatch(cx, handle, PlatformInput::Scroll(ScrollEvent {
            position, delta, touch_phase: phase.unwrap_or_default(),
            source: if phase.is_some() { ScrollSource::Touch } else { ScrollSource::Pointer },
            ..Default::default()
        }));
    }

    #[cfg(target_os = "linux")]
    fn press(cx: &mut App, handle: WindowHandle<Viewer>, button: MouseButton, position: Point<Pixels>) {
        dispatch(cx, handle, PlatformInput::MouseDown(MouseDownEvent {
            button, position, modifiers: Modifiers::default(), click_count: 1, first_mouse: false,
        }));
    }

    #[cfg(target_os = "linux")]
    fn release(cx: &mut App, handle: WindowHandle<Viewer>, button: MouseButton, position: Point<Pixels>) {
        dispatch(cx, handle, PlatformInput::MouseUp(gpui::MouseUpEvent { button, position, modifiers: Modifiers::default(), click_count: 1 }));
    }

    #[cfg(target_os = "linux")]
    fn hovered(cx: &mut App, handle: WindowHandle<Viewer>) -> Option<SharedString> {
        handle.update(cx, |viewer, _, _| viewer.tile_bar.hover.as_ref().map(|hover| hover.id.clone())).unwrap()
    }

    /// Moves the pointer onto the tick of the tile `id`, and returns where that is.
    #[cfg(target_os = "linux")]
    fn hover(cx: &mut App, handle: WindowHandle<Viewer>, bar: Point<Pixels>, id: &str) -> Point<Pixels> {
        (-120..120).map(|x| point(bar.x + px(x as f32), bar.y)).find(|&position| {
            dispatch(cx, handle, PlatformInput::MouseMove(MouseMoveEvent { position, modifiers: Modifiers::default(), pressed_button: None }));
            hovered(cx, handle).as_deref() == Some(id)
        }).expect("the tile has no tick")
    }

    /// The selected tile and where the view rests.
    #[cfg(target_os = "linux")]
    fn place(cx: &mut App, handle: WindowHandle<Viewer>) -> (String, [f64; 2]) {
        handle.update(cx, |viewer, _, _| {
            viewer.finish_glide();
            (viewer.selection.single().unwrap_or("none").to_owned(), viewer.camera.offset)
        }).unwrap()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_scroll_stays_with_what_it_began_over() {
        use TouchPhase::*;
        if !with_tile_bar("viewer::tile_bar::tests::a_scroll_stays_with_what_it_began_over") { return }
        with_keyboard_board(row([0, 1, 2, 3, 4]), |cx, handle| {
            let bar = handle.update(cx, |viewer, window, _| tile_bar_middle(viewer, window)).unwrap();
            let board = point(bar.x, bar.y - px(200.));
            draw(cx, handle);
            scroll(cx, handle, bar, notch(), None);
            scroll(cx, handle, board, notch(), None);
            assert_eq!(place(cx, handle).0, "obj_1", "the board took a wheel that the bar had");

            // Longer than a turn of the wheel rests.
            std::thread::sleep(std::time::Duration::from_millis(300));
            draw(cx, handle);
            let (_, [_, before]) = place(cx, handle);
            scroll(cx, handle, board, notch(), None);
            let (_, [_, panned]) = place(cx, handle);
            scroll(cx, handle, bar, notch(), None);
            let (tile, [_, further]) = place(cx, handle);
            assert_eq!(tile, "obj_1", "the bar took a wheel that the board had");
            assert!(panned < before && (further - panned - (panned - before)).abs() < 1e-6, "{before} {panned} {further}");

            draw(cx, handle);
            for (at, phase, y, tile) in [(bar, Started, -20., "obj_1"), (board, Moved, -10., "obj_2")] {
                scroll(cx, handle, at, dragged(0., y), Some(phase));
                assert_eq!(place(cx, handle).0, tile);
            }
            let landed = place(cx, handle);
            for (phase, y) in [(Ended, 0.), (Moved, -90.), (Moved, -90.)] {
                scroll(cx, handle, board, dragged(0., y), Some(phase));
                assert_eq!(place(cx, handle), landed, "the momentum of a scroll over the bar moved something");
            }
            scroll(cx, handle, board, dragged(0., -20.), Some(Started));
            scroll(cx, handle, bar, dragged(0., -90.), Some(Moved));
            let (tile, [x, y]) = place(cx, handle);
            assert_eq!((tile.as_str(), x), ("obj_2", landed.1[0]), "the bar took the fingers that the board had");
            assert!((landed.1[1] - 110. - y).abs() < 1e-3, "{y}");
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stray_phased_momentum_over_the_bar_moves_neither_the_bar_nor_the_board() {
        use TouchPhase::*;
        if !with_tile_bar("viewer::tile_bar::tests::stray_phased_momentum_over_the_bar_moves_neither_the_bar_nor_the_board") {
            return;
        }
        with_keyboard_board(row([0, 1, 2, 3, 4]), |cx, handle| {
            let bar = handle.update(cx, |viewer, window, _| tile_bar_middle(viewer, window)).unwrap();
            let board = point(bar.x, bar.y - px(200.));
            draw(cx, handle);
            let before = place(cx, handle);
            for (at, phase) in [(bar, Moved), (bar, Ended), (board, Moved)] {
                scroll(cx, handle, at, dragged(0., -60.), Some(phase));
                assert_eq!(place(cx, handle), before, "stray momentum over the bar moved the bar or board");
            }
            // A fresh gesture afterward works normally.
            scroll(cx, handle, bar, dragged(0., -30.), Some(Started));
            assert_eq!(place(cx, handle).0, "obj_0");
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_step_waits_for_what_the_pointer_and_the_wheel_do_already() {
        use TouchPhase::*;
        if !with_tile_bar("viewer::tile_bar::tests::a_step_waits_for_what_the_pointer_and_the_wheel_do_already") { return }
        with_keyboard_board(row([0, 1, 2, 3, 4]), |cx, handle| {
            let bar = handle.update(cx, |viewer, window, _| tile_bar_middle(viewer, window)).unwrap();
            let tile = point(px(150.), px(200.));
            draw(cx, handle);
            let level = |cx: &mut App| handle.update(cx, |viewer, _, _| viewer.scene.as_ref().unwrap().object("obj_0").unwrap().level()).unwrap();
            for (position, grown) in [(tile, 1.15), (bar, 1.3)] {
                dispatch(cx, handle, PlatformInput::Scroll(ScrollEvent {
                    position, delta: ScrollDelta::Lines(point(0., 3.)),
                    modifiers: Modifiers { control: true, alt: true, ..Default::default() }, ..Default::default()
                }));
                assert_eq!((level(cx), place(cx, handle).0.as_str()), (Some(grown), "none"), "the bar took a zoom of a tile");
            }

            press(cx, handle, MouseButton::Middle, tile);
            scroll(cx, handle, bar, notch(), None);
            assert_eq!(place(cx, handle).0, "none", "the bar stepped while the middle button held the board");
            release(cx, handle, MouseButton::Middle, tile);

            // A click ends a scroll of the board, whose momentum then moves nothing.
            scroll(cx, handle, tile, dragged(0., -20.), Some(Started));
            let first = hover(cx, handle, bar, "obj_0");
            press(cx, handle, MouseButton::Left, first);
            let landed = place(cx, handle);
            assert_eq!(landed.0, "obj_0");
            for at in [bar, tile, bar] {
                scroll(cx, handle, at, dragged(0., -90.), Some(Moved));
                assert_eq!(place(cx, handle), landed);
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_step_takes_the_keys_from_the_work_panel() {
        if !with_tile_bar("viewer::tile_bar::tests::a_step_takes_the_keys_from_the_work_panel") { return }
        with_keyboard_board(row([0, 1, 2, 3, 4]), |cx, handle| {
            let bar = handle.update(cx, |viewer, window, _| {
                viewer.set_drawer(true);
                tile_bar_middle(viewer, window)
            }).unwrap();
            draw(cx, handle);
            scroll(cx, handle, bar, notch(), None);
            assert_eq!(place(cx, handle).0, "obj_0");
            handle.update(cx, |viewer, window, cx| press_viewer_key(viewer, window, cx, "tab")).unwrap();
            assert_eq!(place(cx, handle).0, "obj_1");
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hyper_arrows_step_through_every_tile_and_zoom_the_one_shown() {
        let mut tiles: Vec<Value> = (0..3).map(|at| tile(&format!("obj_{at}"), f64::from(at) * 700., 0., 400.)).collect();
        tiles[1]["type"] = "terminal".into();
        with_keyboard_board(Value::Array(tiles), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let [left, right, up, down] = [
                    "ctrl-alt-shift-super-left", "ctrl-alt-shift-super-right", "ctrl-alt-shift-super-up", "ctrl-alt-shift-super-down",
                ];
                for (key, id) in [(right, "obj_0"), (right, "obj_1"), (right, "obj_2"), (right, "obj_0"), (left, "obj_2")] {
                    press_viewer_key(viewer, window, cx, key);
                    assert_eq!(viewer.selection.single(), Some(id));
                }
                viewer.selection.select("obj_1");
                viewer.terminals.focus("obj_1".into());
                press_viewer_key(viewer, window, cx, right);
                assert_eq!(viewer.selection.single(), Some("obj_2"));
                assert_eq!(viewer.terminals.typing(), None);

                viewer.camera.set_expanded_zoom(true, [0., 0.]);
                viewer.camera.zoom_to(0.6, [0., 0.]);
                for (key, percent) in [(up, 75.), (up, 100.), (up, 125.), (down, 100.), (down, 75.), (down, 50.), (down, 25.), (down, 25.)] {
                    press_viewer_key(viewer, window, cx, key);
                    assert_eq!((viewer.camera.zoom() * 100.).round(), percent);
                    assert_eq!(viewer.selection.single(), Some("obj_2"));
                }
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_run_of_scrolling_ends_where_the_user_goes_elsewhere() {
        if !with_tile_bar("viewer::tile_bar::tests::a_run_of_scrolling_ends_where_the_user_goes_elsewhere") { return }
        with_keyboard_board(row([0, 1, 2, 3, 4]), |cx, handle| {
            let bar = handle.update(cx, |viewer, window, _| tile_bar_middle(viewer, window)).unwrap();
            let goes: [fn(&mut Viewer); 2] = [|viewer| viewer.camera.pan([40., 30.]), |viewer| viewer.selection.select("obj_3")];
            for goes in goes {
                draw(cx, handle);
                scroll(cx, handle, bar, notch(), None);
                place(cx, handle);
                handle.update(cx, |viewer, _, _| goes(viewer)).unwrap();
                let left = place(cx, handle);
                scroll(cx, handle, bar, notch(), None);
                assert_ne!(place(cx, handle).0, left.0);
                handle.update(cx, |viewer, window, cx| viewer.navigate(Step::Back, window, cx)).unwrap();
                assert_eq!(place(cx, handle), left, "Back went past where the user was");
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_held_key_goes_on_at_its_pace_as_one_back() {
        let tiles: Vec<Value> = (0..5).map(|at| tile(&format!("obj_{at}"), f64::from(at) * 700., 0., 400.)).collect();
        with_keyboard_board(Value::Array(tiles), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let at = |viewer: &Viewer| viewer.selection.single().map(str::to_owned);
                viewer.step_key(Action::NextTile, false, window, cx);
                viewer.step_key(Action::NextTile, true, window, cx);
                assert_eq!(at(viewer).as_deref(), Some("obj_0"), "a repeat came too soon");
                for id in ["obj_1", "obj_2", "obj_3"] {
                    viewer.tile_bar.keyed = Instant::now().checked_sub(Duration::from_millis(250));
                    viewer.step_key(Action::NextTile, true, window, cx);
                    assert_eq!(at(viewer).as_deref(), Some(id));
                }
                viewer.navigate(Step::Back, window, cx);
                assert_eq!(at(viewer), None);

                // Two presses are two, however close.
                viewer.step_key(Action::NextTile, false, window, cx);
                viewer.step_key(Action::NextTile, false, window, cx);
                viewer.navigate(Step::Back, window, cx);
                assert_eq!(at(viewer).as_deref(), Some("obj_0"));
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_tick_cannot_land_on_a_question_archived_after_paint() {
        if !with_tile_bar("viewer::tile_bar::tests::a_tick_cannot_land_on_a_question_archived_after_paint") { return }
        let mut objects = row([0, 1, 2, 3, 4]);
        objects[1]["type"] = json!("question");
        objects[1]["props"] = json!({"question": "Shipped?", "status": "answered"});
        with_keyboard_board(objects.clone(), move |cx, handle| {
            let bar = handle.update(cx, |viewer, window, _| tile_bar_middle(viewer, window)).unwrap();
            draw(cx, handle);
            let tick = hover(cx, handle, bar, "obj_1");
            let before = place(cx, handle);
            handle.update(cx, |viewer, window, _| {
                objects[1]["props"]["archived"] = json!(true);
                let scene = keyboard_scene("brd_keyboard", Some("open_keyboard"), objects);
                viewer.install(scene, viewer.viewport(window));
                assert!(viewer.scene.as_ref().unwrap().object("obj_1").unwrap().archived());
            }).unwrap();

            press(cx, handle, MouseButton::Left, tick);
            assert_eq!(place(cx, handle), before, "the stale tick landed on an invisible question");
            handle.update(cx, |viewer, _, _| assert!(!viewer.navigation.can_step(Step::Back))).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_tick_is_the_tile_that_it_was_drawn_for() {
        if !with_tile_bar("viewer::tile_bar::tests::a_tick_is_the_tile_that_it_was_drawn_for") { return }
        with_keyboard_board(row([0, 1, 2, 3, 4]), |cx, handle| {
            let bar = handle.update(cx, |viewer, window, _| tile_bar_middle(viewer, window)).unwrap();
            draw(cx, handle);
            let second = hover(cx, handle, bar, "obj_1");
            handle.update(cx, |viewer, window, _| {
                let scene = keyboard_scene("brd_keyboard", Some("open_keyboard"), row([1, 0, 2, 3, 4]));
                viewer.install(scene, viewer.viewport(window));
            }).unwrap();
            press(cx, handle, MouseButton::Left, second);
            assert_eq!(place(cx, handle).0, "obj_1", "a click went to a tile that the tick did not show yet");

            // The pointer rests, and what is under it changes.
            draw(cx, handle);
            assert_eq!(hovered(cx, handle).as_deref(), Some("obj_0"), "the preview is of a tile whose tick went elsewhere");
            press(cx, handle, MouseButton::Left, second);
            assert_eq!(place(cx, handle).0, "obj_0");
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_step_shows_all_of_a_tile_from_any_zoom() {
        let mut tiles: Vec<Value> = (0..2).map(|at| tile(&format!("obj_{at}"), f64::from(at) * 9000., 0., 400.)).collect();
        tiles[1]["frame"]["h"] = json!(4000.);
        with_keyboard_board(Value::Array(tiles), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.camera.zoom_to(0.1, [0., 0.]);
                viewer.step_tile_bar(1, StepOrigin::Click, window, cx);
                viewer.finish_glide();
                assert_eq!(viewer.camera.zoom(), 1.);
                viewer.step_tile_bar(1, StepOrigin::Click, window, cx);
                viewer.finish_glide();
                let clear = viewer.clear_of_chrome(viewer.viewport(window));
                let shown = viewer.camera.screen_frame(viewer.selected_frame().unwrap());
                assert!(shown.y >= clear.y && shown.y + shown.h <= clear.y + clear.h, "{shown:?} is not in {clear:?}");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hyper_arrows_act_from_the_prompt_and_keep_its_text() {
        let tiles: Vec<Value> = (0..3).map(|at| tile(&format!("obj_{at}"), f64::from(at) * 700., 0., 400.)).collect();
        with_keyboard_board(Value::Array(tiles), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.selection.select("obj_0");
                viewer.composer.open();
                viewer.camera.zoom_to(0.5, [0., 0.]);
                press_viewer_key(viewer, window, cx, "ctrl-alt-shift-super-up");
                assert_eq!(viewer.camera.zoom(), 0.75);
                assert!(viewer.composer.focused());
                press_viewer_key(viewer, window, cx, "ctrl-alt-shift-super-right");
                assert_eq!(viewer.selection.single(), Some("obj_1"));
                assert!(!viewer.composer.focused());
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wheel_after_keyboard_step_keeps_the_keyboard_stop_on_back() {
        let tiles: Vec<Value> = (0..6).map(|at| tile(&format!("obj_{at}"), f64::from(at) * 700., 0., 400.)).collect();
        with_keyboard_board(Value::Array(tiles), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let at = |viewer: &Viewer| viewer.selection.single().map(str::to_owned);
                viewer.go_to_tick("obj_0".into(), StepOrigin::Click, window, cx);

                // Keyboard tap followed immediately by wheel scrolling keeps the keyboard stop.
                viewer.step_key(Action::NextTile, false, window, cx);
                assert_eq!(at(viewer).as_deref(), Some("obj_1"));
                viewer.step_tile_bar(1, StepOrigin::Wheel, window, cx);
                viewer.step_tile_bar(1, StepOrigin::Wheel, window, cx);
                assert_eq!(at(viewer).as_deref(), Some("obj_3"));
                viewer.navigate(Step::Back, window, cx);
                assert_eq!(at(viewer).as_deref(), Some("obj_1"));
                viewer.navigate(Step::Back, window, cx);
                assert_eq!(at(viewer).as_deref(), Some("obj_0"));

                // Held keyboard run followed immediately by wheel scrolling keeps the held stop.
                viewer.step_key(Action::NextTile, false, window, cx);
                for _ in 0..2 {
                    viewer.tile_bar.keyed = Instant::now().checked_sub(Duration::from_millis(250));
                    viewer.step_key(Action::NextTile, true, window, cx);
                }
                assert_eq!(at(viewer).as_deref(), Some("obj_3"));
                viewer.tile_bar.end_key_run();
                viewer.step_tile_bar(1, StepOrigin::Wheel, window, cx);
                viewer.step_tile_bar(1, StepOrigin::Wheel, window, cx);
                assert_eq!(at(viewer).as_deref(), Some("obj_5"));
                viewer.navigate(Step::Back, window, cx);
                assert_eq!(at(viewer).as_deref(), Some("obj_3"));
                viewer.navigate(Step::Back, window, cx);
                assert_eq!(at(viewer).as_deref(), Some("obj_0"));
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn releasing_modifiers_before_arrow_does_not_leak_into_terminal_or_pan_board() {
        use gpui::{KeyDownEvent, KeyUpEvent, Keystroke};

        let mut tiles: Vec<Value> = (0..4).map(|at| tile(&format!("obj_{at}"), f64::from(at) * 700., 0., 400.)).collect();
        tiles[1]["type"] = "terminal".into();
        with_keyboard_board(Value::Array(tiles), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let (input, _stopped) = super::super::terminal_view::tests::record_terminal(viewer, "obj_1");
                viewer.selection.select("obj_1");
                viewer.terminals.focus("obj_1".into());
                viewer.camera.zoom_to(0.5, [0., 0.]);

                let hyper_up = Keystroke::parse("ctrl-alt-shift-super-up").unwrap();
                let ctrl_up = Keystroke::parse("ctrl-up").unwrap();
                let bare_up = Keystroke::parse("up").unwrap();
                viewer.key_down(&KeyDownEvent {
                    native_key_code: Some(111), keystroke: hyper_up, is_held: false, prefer_character_input: false,
                }, window, cx);
                assert_eq!((viewer.camera.zoom() * 100.).round(), 75.);
                assert_eq!(viewer.terminals.typing(), Some("obj_1"));

                // Modifiers lift before Up: partial and bare repeats plus key-up must not reach the PTY.
                for stroke in [&ctrl_up, &bare_up, &bare_up] {
                    viewer.key_down(&KeyDownEvent {
                        native_key_code: Some(111), keystroke: stroke.clone(), is_held: true, prefer_character_input: false,
                    }, window, cx);
                }
                viewer.key_up(&KeyUpEvent { native_key_code: Some(111), keystroke: bare_up.clone() }, window, cx);
                assert!(input.try_recv().is_none(), "arrow leaked into live terminal");

                // A fresh Up press after release reaches the terminal normally.
                viewer.key_down(&KeyDownEvent {
                    native_key_code: Some(111), keystroke: bare_up.clone(), is_held: false, prefer_character_input: false,
                }, window, cx);
                viewer.key_up(&KeyUpEvent { native_key_code: Some(111), keystroke: bare_up }, window, cx);
                assert_eq!(input.try_recv().unwrap(), b"\x1b[A");

                // On the board, releasing modifiers before Right must not pan the camera off the landed tile.
                viewer.go_to_tick("obj_0".into(), StepOrigin::Click, window, cx);
                let hyper_right = Keystroke::parse("ctrl-alt-shift-super-right").unwrap();
                let bare_right = Keystroke::parse("right").unwrap();
                viewer.key_down(&KeyDownEvent {
                    native_key_code: Some(114), keystroke: hyper_right, is_held: false, prefer_character_input: false,
                }, window, cx);
                viewer.finish_glide();
                let landed = viewer.camera.offset;
                for _ in 0..3 {
                    viewer.key_down(&KeyDownEvent {
                        native_key_code: Some(114), keystroke: bare_right.clone(), is_held: true, prefer_character_input: false,
                    }, window, cx);
                }
                viewer.key_up(&KeyUpEvent { native_key_code: Some(114), keystroke: bare_right }, window, cx);
                assert_eq!(viewer.camera.offset, landed);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn holding_hyper_arrows_from_note_editor_repeats_and_does_not_leak_bare_arrows() {
        use gpui::{KeyDownEvent, KeyUpEvent, Keystroke};

        let mut tiles: Vec<Value> = (0..4).map(|at| tile(&format!("obj_{at}"), f64::from(at) * 700., 0., 400.)).collect();
        tiles[0]["props"]["markdown"] = json!("line one\nline two");
        with_keyboard_board(Value::Array(tiles), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.selection.select("obj_0");
                viewer.edit_selected(window, cx);
                assert!(viewer.edits.texts.open.is_some());

                // Hold Hyper+Up inside the open note editor, then lift modifiers before Up: editor stays open, no caret move.
                viewer.camera.zoom_to(0.5, [0., 0.]);
                let hyper_up = Keystroke::parse("ctrl-alt-shift-super-up").unwrap();
                let bare_up = Keystroke::parse("up").unwrap();
                viewer.key_down(&KeyDownEvent {
                    native_key_code: Some(111), keystroke: hyper_up, is_held: false, prefer_character_input: false,
                }, window, cx);
                assert_eq!((viewer.camera.zoom() * 100.).round(), 75.);
                assert!(viewer.edits.texts.open.is_some());
                let line_before = viewer.edits.texts.open.as_ref().unwrap().line();
                assert_eq!(line_before, 2);
                viewer.key_down(&KeyDownEvent {
                    native_key_code: Some(111), keystroke: bare_up.clone(), is_held: true, prefer_character_input: false,
                }, window, cx);
                viewer.key_up(&KeyUpEvent { native_key_code: Some(111), keystroke: bare_up }, window, cx);
                assert_eq!(viewer.edits.texts.open.as_ref().unwrap().line(), line_before);

                // Hold Hyper+Right from the open note editor: leave_text must not latch repeats.
                let hyper_right = Keystroke::parse("ctrl-alt-shift-super-right").unwrap();
                viewer.key_down(&KeyDownEvent {
                    native_key_code: Some(114), keystroke: hyper_right.clone(), is_held: false, prefer_character_input: false,
                }, window, cx);
                assert!(viewer.edits.texts.open.is_none());
                assert_eq!(viewer.selection.single(), Some("obj_1"));
                viewer.tile_bar.keyed = Instant::now().checked_sub(Duration::from_millis(250));
                viewer.key_down(&KeyDownEvent {
                    native_key_code: Some(114), keystroke: hyper_right.clone(), is_held: true, prefer_character_input: false,
                }, window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_2"));
                viewer.key_up(&KeyUpEvent { native_key_code: Some(114), keystroke: hyper_right }, window, cx);
                viewer.navigate(Step::Back, window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_0"));
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rebound_tile_step_never_steals_altgr_or_ctrl_x_from_focused_terminal() {
        use gpui::{KeyDownEvent, Keystroke, Modifiers};

        let mut tiles: Vec<Value> = (0..3).map(|at| tile(&format!("obj_{at}"), f64::from(at) * 700., 0., 400.)).collect();
        tiles[1]["type"] = "terminal".into();
        with_keyboard_board(Value::Array(tiles), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let (input, _stopped) = super::super::terminal_view::tests::record_terminal(viewer, "obj_1");
                viewer.selection.select("obj_1");
                viewer.terminals.focus("obj_1".into());

                viewer.shortcuts.rebind_for_test(Action::NextTile, &Keystroke::parse("ctrl-alt-q").unwrap());
                viewer.key_down(&KeyDownEvent {
                    native_key_code: None,
                    keystroke: Keystroke {
                        modifiers: Modifiers { control: true, alt: true, ..Default::default() },
                        key: "q".into(),
                        key_char: Some("@".into()),
                    },
                    is_held: false,
                    prefer_character_input: true,
                }, window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_1"));
                assert_eq!(input.try_recv().unwrap(), b"@");

                viewer.shortcuts.rebind_for_test(Action::NextTile, &Keystroke::parse("ctrl-x").unwrap());
                viewer.key_down(&KeyDownEvent {
                    native_key_code: None,
                    keystroke: Keystroke::parse("ctrl-x").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                }, window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_1"));
                assert_eq!(input.try_recv().unwrap(), b"\x18");

                // Ctrl+Shift+C is a terminal editing shortcut that lookup_from_terminal allows; tile_editing_shortcut must keep it with the terminal.
                viewer.shortcuts.rebind_for_test(Action::NextTile, &Keystroke::parse("ctrl-shift-c").unwrap());
                viewer.key_down(&KeyDownEvent {
                    native_key_code: None,
                    keystroke: Keystroke::parse("ctrl-shift-c").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                }, window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_1"));
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn x11_pruned_release_ends_back_run_but_suppresses_kitty_key_up_once() {
        use gpui::{KeyDownEvent, KeyUpEvent, Keystroke};

        let mut tiles: Vec<Value> = (0..3).map(|at| tile(&format!("obj_{at}"), f64::from(at) * 700., 0., 400.)).collect();
        tiles[1]["type"] = "terminal".into();
        with_keyboard_board(Value::Array(tiles), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                // Kitty keyboard protocol flag 2 (EVENTS): terminal reports key releases.
                let (input, _stopped) = super::super::terminal_view::tests::record_terminal_with_modes(viewer, "obj_1", b"\x1b[>2u");
                viewer.selection.select("obj_1");
                viewer.terminals.focus("obj_1".into());
                viewer.camera.zoom_to(0.5, [0., 0.]);

                let hyper_up = Keystroke::parse("ctrl-alt-shift-super-up").unwrap();
                let bare_up = Keystroke::parse("up").unwrap();
                viewer.key_down(&KeyDownEvent {
                    native_key_code: None, keystroke: hyper_up, is_held: false, prefer_character_input: false,
                }, window, cx);
                assert_eq!((viewer.camera.zoom() * 100.).round(), 75.);
                // Simulate the private X11 connection draining Release(111) during ModifiersChanged before GPUI's KeyUp.
                viewer.step_keys.set_last_x11_code_for_test(111);
                assert!(viewer.step_keys.prune_x11_tile_steps(|code| code != 111));
                viewer.tile_bar.end_key_run();

                // GPUI's delayed KeyUp must still be consumed once and must not reach the Kitty release-mode PTY.
                viewer.key_up(&KeyUpEvent { native_key_code: None, keystroke: bare_up.clone() }, window, cx);
                assert!(input.try_recv().is_none(), "unsolicited Kitty release leaked to PTY");

                // A fresh Up press + release afterwards reaches the Kitty PTY normally.
                viewer.key_down(&KeyDownEvent {
                    native_key_code: None, keystroke: bare_up.clone(), is_held: false, prefer_character_input: false,
                }, window, cx);
                viewer.key_up(&KeyUpEvent { native_key_code: None, keystroke: bare_up }, window, cx);
                assert_eq!(input.try_recv().unwrap(), b"\x1b[A");
                assert_eq!(input.try_recv().unwrap(), b"\x1b[1;1:3A");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn default_hyper_arrows_act_from_focused_markdown_link_without_changing_link_keys() {
        use gpui::{AnyWindowHandle, KeyDownEvent, KeyUpEvent, Keystroke, PlatformInput};

        let mut tiles: Vec<Value> = (0..3).map(|at| tile(&format!("obj_{at}"), f64::from(at) * 700., 0., 400.)).collect();
        tiles[0]["props"]["markdown"] = json!("See [target](easl:object/obj_2).");
        with_keyboard_board(Value::Array(tiles), |cx, handle| {
            let window: AnyWindowHandle = handle.into();
            let draw = |cx: &mut gpui::App| window.update(cx, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
            let press = |cx: &mut gpui::App, chord: &'static str| {
                let keystroke = Keystroke::parse(chord).unwrap();
                window.update(cx, |_, window, cx| {
                    window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                        native_key_code: None, keystroke: keystroke.clone(), is_held: false, prefer_character_input: false,
                    }), cx);
                    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent {
                        native_key_code: None, keystroke,
                    }), cx);
                }).unwrap();
            };

            handle.update(cx, |viewer, _, _| {
                viewer.selection.select("obj_0");
            }).unwrap();
            draw(cx);
            // Tab focuses the Markdown link inside obj_0.
            press(cx, "tab");
            handle.update(cx, |viewer, window, _| {
                assert!(!viewer.keyboard.is_focused(window), "Tab should focus the Markdown link");
                viewer.camera.zoom_to(1., [0., 0.]);
            }).unwrap();

            // Hyper+Down zooms while keeping focus on the link.
            press(cx, "ctrl-alt-shift-super-down");
            handle.update(cx, |viewer, window, _| {
                assert_eq!((viewer.camera.zoom() * 100.).round(), 75.);
                assert!(!viewer.keyboard.is_focused(window));
            }).unwrap();

            // Hyper+Right steps to obj_1 and returns focus to the board.
            press(cx, "ctrl-alt-shift-super-right");
            handle.update(cx, |viewer, window, cx| {
                assert_eq!(viewer.selection.single(), Some("obj_1"));
                assert!(viewer.keyboard.is_focused(window));
                viewer.go_to_tick("obj_0".into(), StepOrigin::Click, window, cx);
                viewer.finish_glide();
            }).unwrap();
            draw(cx);

            // Escape still leaves link focus, and Enter still activates the link.
            press(cx, "tab");
            handle.update(cx, |viewer, window, _| assert!(!viewer.keyboard.is_focused(window))).unwrap();
            press(cx, "escape");
            handle.update(cx, |viewer, window, _| assert!(viewer.keyboard.is_focused(window))).unwrap();

            press(cx, "tab");
            handle.update(cx, |viewer, window, _| assert!(!viewer.keyboard.is_focused(window))).unwrap();
            press(cx, "enter");
            handle.update(cx, |viewer, _, _| assert_eq!(viewer.selection.single(), Some("obj_2"))).unwrap();
        });
    }
}
