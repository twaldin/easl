//! Native board chrome for the runtime's declarative panels. Only an explicit button activation dispatches a Press.
use super::{
    Availability, ChromeTextSize, Frame, Tool, Viewer, app_menu, board_tabs::BoardKey, pixels,
    shortcuts_config::Action, style, xy,
};
use crate::palette::{ACCENT, DONE, ERROR, FOCUS_RING, HAIRLINE, HIGHLIGHT, INK, MUTED, STALE, rgb};
use easl_desktop::{BoardObject, Scene, WorkState, mods::{Generation, Item, Mod, Panel, Part, Place, Press, Tone}};
use gpui::{
    App, AvailableSpace, Bounds, ClickEvent, Context, CursorStyle, DispatchPhase, Div, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Role, SharedString, Stateful, Window,
    canvas, div, point, prelude::*, px, size,
};
use std::{cell::{Cell, RefCell}, collections::HashMap, rc::Rc, sync::Arc};

const EDGES: [Place; 4] = [Place::Top, Place::Bottom, Place::Left, Place::Right];
const PLACES: [Place; 6] = [Place::Top, Place::Bottom, Place::Left, Place::Right, Place::Float, Place::Prompt];
const GAP: f64 = 8.;

#[derive(Clone, Copy)]
pub(super) struct Layout {
    pub(super) board: Frame,
    docks: [Option<Frame>; 4],
}

impl Layout {
    fn new(room: Frame, occupied: [bool; 4], scale: f64) -> Self {
        let [top, bottom, left, right] = occupied;
        // Opposite docks together leave at least half the board in either direction.
        let h = (104. * scale).min(room.h / 4.).floor();
        let w = (208. * scale).min(room.w / 4.).floor();
        let top = if top && h >= 48. * scale && room.w >= 96. * scale { h } else { 0. };
        let bottom = if bottom && h >= 48. * scale && room.w >= 96. * scale { h } else { 0. };
        let middle = Frame { y: room.y + top, h: room.h - top - bottom, ..room };
        let left = if left && w >= 96. * scale && middle.h >= 48. * scale { w } else { 0. };
        let right = if right && w >= 96. * scale && middle.h >= 48. * scale { w } else { 0. };
        let docks = [
            (top > 0.).then_some(Frame { h: top, ..room }),
            (bottom > 0.).then_some(Frame { y: room.y + room.h - bottom, h: bottom, ..room }),
            (left > 0.).then_some(Frame { w: left, ..middle }),
            (right > 0.).then_some(Frame { x: room.x + room.w - right, w: right, ..middle }),
        ];
        let board = Frame { x: room.x + left, w: room.w - left - right, ..middle };
        Self { board, docks }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct PanelId(Arc<str>, usize);

/// Same lifetime and coordinate space as other board chrome, not the scene's camera.
struct Held {
    panel: PanelId,
    pointer: [f64; 2],
    offset: [f64; 2],
}

#[derive(Default)]
pub(super) struct ModChrome {
    mods: Arc<[Mod]>,
    occupied: [bool; 6],
    replaces: [bool; 6],
    layout: Option<Layout>,
    floated: HashMap<PanelId, [f64; 2]>,
    held: Option<Held>,
    front: Option<PanelId>,
    key: Option<Button>,
    painted: Rc<RefCell<Painted>>,
}

#[derive(Clone, PartialEq, Eq)]
struct BoardScope {
    board: BoardKey,
    link: u64,
    epoch: u64,
    opening: Option<String>,
}

#[derive(Clone)]
enum Target {
    Press(usize),
    Agent {
        list: usize,
        scope: Rc<BoardScope>,
        terminal: SharedString,
    },
}

/// The exact button rendered by this generation, shared by mouse and keyboard activation.
#[derive(Clone)]
struct Button {
    name: Arc<str>,
    generation: Generation,
    panels: Arc<[Panel]>,
    panel: usize,
    target: Target,
}

impl Button {
    fn same(&self, other: &Self) -> bool {
        self.generation == other.generation && self.name == other.name
            && Arc::ptr_eq(&self.panels, &other.panels)
            && self.panel == other.panel
            && match (&self.target, &other.target) {
                (Target::Press(a), Target::Press(b)) => a == b,
                (
                    Target::Agent { list: a_list, scope: a_scope, terminal: a_id },
                    Target::Agent { list: b_list, scope: b_scope, terminal: b_id },
                ) => a_list == b_list && a_scope == b_scope && a_id == b_id,
                _ => false,
            }
    }

    fn matches_scope(&self, viewer: &Viewer) -> bool {
        match &self.target {
            Target::Press(_) => true,
            Target::Agent { scope, .. } => viewer.matches_mod_board(scope),
        }
    }

    fn press(&self, viewer: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>) {
        match &self.target {
            Target::Press(index) => {
                let mut index = *index;
                let press = button_at(&self.panels[self.panel].items, &mut index)
                    .expect("button came from this panel");
                viewer.press_mod(&self.name, self.generation, press, window, cx);
            }
            Target::Agent { scope, terminal, .. } => {
                viewer.jump_mod_agent(&self.name, self.generation, &self.panels, scope, terminal, window, cx);
            }
        }
    }
}

fn live_local_terminal<'a>(scene: &'a Scene, id: &str) -> Option<&'a BoardObject> {
    scene.terminal(id).filter(|object| !object.archived() && object.drawable_frame().is_some())
}

#[derive(Default)]
struct Painted {
    buttons: Vec<(Button, Bounds<Pixels>)>,
    highlighted: Option<usize>,
}

impl Painted {
    fn cover(&mut self, surface: Bounds<Pixels>) {
        self.buttons.retain(|(_, button)| !surface.intersects(button));
    }
}

#[derive(Clone, Copy)]
struct PanelRef<'a> {
    owner: &'a Mod,
    index: usize,
}

impl PanelRef<'_> {
    fn id(self) -> PanelId { PanelId(self.owner.name.clone(), self.index) }
    fn panel(&self) -> &Panel { &self.owner.panels[self.index] }
}

fn visible(panel: &Panel) -> bool {
    panel.title.is_some() || !panel.items.is_empty()
}

fn panels(mods: &[Mod]) -> impl Iterator<Item = PanelRef<'_>> {
    mods.iter().filter(|owner| owner.on).flat_map(|owner| {
        owner.panels.iter().enumerate().filter_map(move |(index, panel)| {
            visible(panel).then_some(PanelRef { owner, index })
        })
    })
}

impl ModChrome {
    fn sync(&mut self, mods: Arc<[Mod]>) {
        if Arc::ptr_eq(&self.mods, &mods) {
            return;
        }
        self.occupied = [false; 6];
        self.replaces = [false; 6];
        for entry in panels(&mods) {
            let panel = entry.panel();
            let index = PLACES.iter().position(|&place| panel.place == place).unwrap();
            self.occupied[index] = true;
            self.replaces[index] |= panel.instead == Some(Part::Tools);
        }
        let still_floating = |PanelId(name, index): &PanelId| {
            mods.iter().find(|owner| owner.name == *name).and_then(|owner| owner.panels.get(*index))
                .is_some_and(|panel| panel.place == Place::Float && visible(panel))
        };
        self.floated.retain(|id, _| still_floating(id));
        if self.front.as_ref().is_some_and(|id| !still_floating(id)) {
            self.front = None;
        }
        // A new model can have a different handle at the same panel index.
        self.held = None;
        if self.key.as_ref().is_some_and(|key| !mods.iter().any(|owner| {
            owner.on && owner.name == key.name && owner.generation == key.generation
                && Arc::ptr_eq(&owner.panels, &key.panels)
        })) {
            self.key = None;
        }
        self.mods = mods;
    }

    fn motion(&mut self, at: [f64; 2], pressed: bool) -> bool {
        let Some(held) = &mut self.held else { return false };
        if !pressed {
            self.held = None;
            return true;
        }
        if at == held.pointer {
            return false;
        }
        for (axis, at) in at.into_iter().enumerate() {
            held.offset[axis] += at - held.pointer[axis];
            held.pointer[axis] = at;
        }
        if let Some(offset) = self.floated.get_mut(&held.panel) {
            *offset = held.offset;
        } else {
            self.floated.insert(held.panel.clone(), held.offset);
        }
        true
    }
}

fn at(frame: Frame) -> Div {
    div().absolute().left(pixels(frame.x)).top(pixels(frame.y)).w(pixels(frame.w)).h(pixels(frame.h))
}

fn float_room(board: Frame, bottom_of_pills: f64, below: f64, chrome: ChromeTextSize) -> Option<Frame> {
    let y = bottom_of_pills + GAP;
    let room = Frame { x: board.x + GAP, y, w: board.w - GAP * 2., h: board.y + board.h - y - below - GAP };
    (room.w >= f64::from(chrome.px(96.)) && room.h >= f64::from(chrome.px(54.))).then_some(room)
}

fn prompt_height(board: Frame, chrome: ChromeTextSize) -> Option<Pixels> {
    let h = chrome.px(80.).min(pixels(board.h / 5.));
    (h >= chrome.px(36.) && pixels(board.w) >= chrome.px(120.)).then_some(h)
}

fn float_origin(room: Frame, width: f64, height: f64, offset: Option<[f64; 2]>, order: usize, step: f64, down: f64) -> [f64; 2] {
    let x = (room.w - width).max(0.);
    let y = (room.h - height).max(0.);
    let [left, top] = offset.unwrap_or_else(|| {
        let shift = order as f64 * step;
        [shift % (x + 1.), down.min(y) + shift % ((y - down).max(0.) + 1.)]
    });
    [room.x + left.clamp(0., x), room.y + top.clamp(0., y)]
}

impl Viewer {
    fn mod_chrome_visible(&self) -> bool {
        self.scene.is_some() && !self.hide_board_chrome
    }

    pub(super) fn mod_fit_docks(&self) -> [bool; 5] {
        let [top, bottom, left, right, _, prompt] = self.mod_chrome.occupied;
        [top, bottom, left, right, prompt]
    }

    pub(super) fn mod_layout(&self, room: Frame) -> Layout {
        let occupied = if self.mod_chrome_visible() { self.mod_chrome.occupied[..4].try_into().unwrap() } else { [false; 4] };
        Layout::new(room, occupied, self.chrome_text().px(1.).into())
    }

    fn live_mod_board(&self) -> Option<(&BoardKey, &Scene)> {
        if !matches!(self.availability, Availability::Live) || self.board_tabs.reconnecting() {
            return None;
        }
        let board = self.board_tabs.active_key()?;
        let scene = self.scene.as_ref().filter(|scene| !scene.closed && scene.board == board.board())?;
        Some((board, scene))
    }

    fn matches_mod_board(&self, scope: &BoardScope) -> bool {
        self.live_mod_board().is_some_and(|(board, scene)| {
            board == &scope.board && self.link == scope.link && scene.epoch == scope.epoch && scene.opening == scope.opening
        })
    }

    fn jump_mod_agent(
        &mut self,
        name: &Arc<str>,
        generation: Generation,
        panels: &Arc<[Panel]>,
        scope: &BoardScope,
        terminal: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mod_current = self.shown_mods(cx).iter().any(|owner| {
            owner.on && owner.name == *name && owner.generation == generation && Arc::ptr_eq(&owner.panels, panels)
        });
        if !mod_current || !self.matches_mod_board(scope) {
            self.exit_mod_keys(cx);
            return;
        }
        if !self.mod_chrome_visible()
            || self.dialogs().into_iter().any(|open| open)
            || self.drag.is_some()
            || self.code_input.finding()
            || self.filters_changes()
            || self.code_input.dragging()
            || !self.availability.records_navigation()
        {
            return;
        }
        let Some(scene) = self.scene.as_ref() else { return };
        if live_local_terminal(scene, terminal).is_none() {
            return;
        }
        // Leave composer/answer text focus just like Work and callout navigation, only after stale guards pass.
        self.release_composer();
        self.answering.release();
        self.exit_mod_keys(cx);
        self.go_to_tile(None, terminal, window, cx);
        cx.notify();
    }

    pub(super) fn prepare_mod_chrome(&mut self, room: Frame, cx: &App) -> Layout {
        let shown = self.shown_mods(cx);
        self.mod_chrome.sync(shown);
        if self.mod_chrome.key.as_ref().is_some_and(|key| !key.matches_scope(self)) {
            self.mod_chrome.key = None;
        }
        let layout = self.mod_layout(room);
        self.mod_chrome.layout = Some(layout);
        if !self.mod_chrome_visible() {
            self.mod_chrome.held = None;
        }
        layout
    }

    /// A replacement only counts in a place where the panel has room and is actually shown.
    pub(super) fn mod_replaces_tools(&self, board: Frame) -> bool {
        if !self.mod_chrome_visible() {
            return false;
        }
        let [top, bottom, left, right, float, prompt] = self.mod_chrome.replaces;
        let [shows_top, shows_bottom, shows_left, shows_right] = self.mod_chrome.layout
            .map_or([false; 4], |layout| layout.docks.map(|dock| dock.is_some()));
        top && shows_top || bottom && shows_bottom || left && shows_left || right && shows_right
            // When the toolbar is replaced, the Needs You row starts 12 px into the board.
            || float && {
                let [top, bottom] = self.composer_insets(None, board);
                let pill_bottom = board.y + 12. + f64::from(self.chrome_text().px(26.));
                float_room(board, pill_bottom.max(board.y + top), bottom, self.chrome_text()).is_some()
            }
            || prompt && self.composer_visible() && self.mod_prompt_height(board).is_some()
    }

    fn mod_button_keys(&self, window: &Window) -> bool {
        self.mod_chrome_visible() && self.board_has_keys(window) && !self.drawer && self.drag.is_none()
            && self.edits.texts.open.is_none() && self.edits.texts.fresh.is_none()
    }

    pub(super) fn exit_mod_keys(&mut self, cx: &mut Context<Self>) {
        if self.mod_chrome.key.take().is_some() {
            cx.notify();
        }
    }

    /// F6 enters or exits mod controls, arrows move the ring, and Enter/Space presses the ringed
    /// button. Escape or a mouse press exits. Tab and Shift+Tab still navigate the board.
    pub(super) fn mod_key(&mut self, event: &KeyDownEvent, held: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let key = &event.keystroke;
        if self.mod_chrome.key.is_none() && key.key != "f6" {
            return false;
        }
        if key.modifiers.modified() || !self.mod_button_keys(window)
            || key.key == "f6" && self.app_shortcut(key).is_some()
        {
            self.exit_mod_keys(cx);
            return false;
        }
        let chrome = &mut self.mod_chrome;
        let painted = chrome.painted.borrow();
        let mut press = None;
        match (key.key.as_str(), chrome.key.as_ref()) {
            ("f6", None) if !painted.buttons.is_empty() => {
                if !held {
                    chrome.key = Some(painted.buttons[0].0.clone());
                }
            }
            ("f6" | "escape", Some(_)) => {
                if !held {
                    chrome.key = None;
                }
            }
            ("left" | "up" | "right" | "down", Some(current)) => {
                let len = painted.buttons.len();
                let backwards = matches!(key.key.as_str(), "left" | "up");
                let next = painted.buttons.iter().position(|(button, _)| button.same(current))
                    .map_or(if backwards { len.saturating_sub(1) } else { 0 }, |i| {
                        if backwards { (i + len - 1) % len } else { (i + 1) % len }
                    });
                chrome.key = painted.buttons.get(next).map(|(button, _)| button.clone());
            }
            ("enter" | "space", Some(current)) => {
                if !held {
                    // A second key arriving before the new ring is painted must not activate it.
                    press = painted.highlighted.map(|i| &painted.buttons[i].0)
                        .filter(|button| button.same(current)).cloned();
                }
            }
            (_, Some(_)) => {
                chrome.key = None;
                cx.notify();
                return false;
            }
            _ => return false,
        }
        drop(painted);
        if !held && !matches!(key.key.as_str(), "left" | "up" | "right" | "down") {
            self.capture_navigation_key(event);
        }
        if let Some(button) = press {
            button.press(self, window, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn begin_mod_buttons(&mut self, window: &Window, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let enabled = self.mod_button_keys(window);
        if !enabled {
            self.mod_chrome.key = None;
        }
        let painted = self.mod_chrome.painted.clone();
        if !self.mod_chrome_visible() || !self.mod_chrome.occupied.iter().any(|&shown| shown) {
            let mut painted = painted.borrow_mut();
            painted.buttons.clear();
            painted.highlighted = None;
            return None;
        }
        let mouse = enabled.then(|| cx.listener(|viewer, _: &MouseDownEvent, _, cx| viewer.exit_mod_keys(cx)));
        Some(canvas(|_, _, _| (), move |_, (), window, _| {
            let mut painted = painted.borrow_mut();
            painted.buttons.clear();
            painted.highlighted = None;
            if let Some(mouse) = mouse {
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture { mouse(ev, window, cx); }
                });
            }
        }).absolute().inset_0())
    }

    /// A later, opaque surface masks buttons underneath it, even though they were painted.
    pub(super) fn cover_mod_buttons(&self) -> impl IntoElement + use<> {
        let painted = self.mod_chrome.painted.clone();
        canvas(|_, _, _| (), move |bounds, (), _, _| painted.borrow_mut().cover(bounds)).absolute().inset_0()
    }

    pub(super) fn mod_key_ring(&self) -> Option<impl IntoElement + use<>> {
        let key = self.mod_chrome.key.clone()?;
        let painted = self.mod_chrome.painted.clone();
        Some(canvas(|_, _, _| (), move |_, (), window, _| {
            let mut painted = painted.borrow_mut();
            if let Some(index) = painted.buttons.iter().position(|(button, _)| button.same(&key)) {
                let (_, bounds) = &painted.buttons[index];
                window.paint_quad(gpui::quad(*bounds, style::control(), gpui::transparent_black(),
                    px(2.), rgb(FOCUS_RING), Default::default()));
                painted.highlighted = Some(index);
            }
        }).absolute().inset_0())
    }

    pub(super) fn mod_prompt_height(&self, board: Frame) -> Option<Pixels> {
        if self.hide_board_chrome || !self.mod_chrome.occupied[5] { return None }
        prompt_height(board, self.chrome_text())
    }

    pub(super) fn mod_prompt(&self, cx: &Context<Self>) -> Option<(Pixels, Div)> {
        let board = self.mod_chrome.layout?.board;
        let h = self.mod_prompt_height(board)?;
        let ui = Ui::new(self, cx);
        let max = ui.chrome.px(f32::from(crate::settings::get().prompt_appearance.max_width));
        let width = pixels(board.w - 24.).min(max) - px(2.);
        let row = div().flex_none().h(h).border_b_1().border_color(rgb(HAIRLINE)).occlude()
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .child(ui.rail(&self.mod_chrome.mods, Place::Prompt, 5, width));
        Some((h, row))
    }

    pub(super) fn mod_overlays(&self, layout: Layout, cx: &Context<Self>) -> Option<Div> {
        if !self.mod_chrome_visible() || !self.mod_chrome.occupied[..5].iter().any(|&shown| shown) {
            return None;
        }
        let ui = Ui::new(self, cx);
        let chrome = ui.chrome;
        let mods = &self.mod_chrome.mods;
        let rails = layout.docks.into_iter().zip(EDGES).enumerate().filter_map(|(index, (frame, place))| {
            let frame = frame?;
            Some(surface(at(frame)).child(ui.rail(mods, place, index, pixels(frame.w))))
        });
        let board = layout.board;
        // The Prompt measures its real wrapped height in prepaint, before this sibling.
        let viewer = cx.entity().downgrade();
        let move_float = cx.listener(|viewer: &mut Self, ev: &MouseMoveEvent, _, cx| {
            if viewer.mod_chrome.held.is_some() {
                cx.stop_propagation();
                if viewer.mod_chrome.motion(xy(ev.position), ev.dragging()) {
                    cx.notify();
                }
            }
        });
        let release = cx.listener(|viewer: &mut Self, ev: &MouseUpEvent, _, cx| {
            if ev.button == MouseButton::Left && viewer.mod_chrome.held.is_some() {
                viewer.mod_chrome.motion(xy(ev.position), true);
                viewer.mod_chrome.held = None;
                cx.stop_propagation();
                cx.notify();
            }
        });
        let floats = self.mod_chrome.occupied[4].then(|| {
            let mut floats: Vec<_> = panels(mods).filter(|entry| entry.panel().place == Place::Float)
                .enumerate().map(|(order, entry)| {
                    let id = entry.id();
                    let saved = self.mod_chrome.floated.get(&id).copied();
                    let held = self.mod_chrome.held.as_ref().is_some_and(|hand| hand.panel == id);
                    let raised = self.mod_chrome.front.as_ref() == Some(&id);
                    let placed = Rc::new(Cell::new([0.; 2]));
                    let grip = ui.grip(entry, id, placed.clone(), held);
                    let surface = surface(div()).child(self.cover_mod_buttons());
                    (raised, order, saved, placed, ui.panel(entry, surface, Some(grip)).into_any_element())
                }).collect();
            if let Some(index) = floats.iter().position(|float| float.0) {
                let on_top = floats.remove(index);
                floats.push(on_top);
            }
            canvas(move |_, window, cx| {
                let Some(viewer) = viewer.upgrade() else { return Vec::new() };
                let viewer = viewer.read(cx);
                // Use the same row as callouts, including when they have to go below the toolbar.
                let pill_height = f64::from(chrome.px(26.));
                let (pill_top, _) = viewer.beside_toolbar(board, 12., pill_height, f64::from(chrome.px(super::drawing_toolbar::CALLOUT_SIDE_MIN)));
                let [top, bottom] = viewer.composer_insets(None, board);
                let Some(room) = float_room(board, (pill_top + pill_height).max(board.y + top), bottom, chrome)
                    else { return Vec::new() };
                let width = chrome.px(256.).min(pixels(room.w));
                let height = chrome.px(196.).min(pixels(room.h));
                let down = if viewer.mod_replaces_tools(board) {
                    0.
                } else {
                    (board.y + GAP + f64::from(chrome.px(80.)) - room.y).max(0.)
                };
                floats.into_iter().map(|(_, order, saved, placed, mut panel)| {
                    let measured = panel.layout_as_root(size(AvailableSpace::Definite(width), AvailableSpace::Definite(height)), window, cx);
                    let [x, y] = float_origin(room, measured.width.into(), measured.height.into(), saved, order, chrome.px(24.).into(), down);
                    placed.set([x - room.x, y - room.y]);
                    panel.prepaint_at(point(pixels(x), pixels(y)), window, cx);
                    panel
                }).collect::<Vec<_>>()
            }, move |_, floats, window, cx| {
                // As with the toolbar's handle, motion and release belong to the active drag, not
                // to the current hover. In particular crossing a sibling dock must not lose it.
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture { move_float(event, window, cx); }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture { release(event, window, cx); }
                });
                for mut panel in floats { panel.paint(window, cx); }
            }).absolute().inset_0()
        });
        Some(div().absolute().inset_0().children(rails).children(floats))
    }
}

/// Only the painted surfaces have a blocking hitbox, never their positioning wrapper.
fn surface(div: Div) -> Div {
    style::floating_bar(div).occlude().on_any_mouse_down(|_, _, cx| cx.stop_propagation())
}

struct Ui<'a, 'cx> {
    chrome: ChromeTextSize,
    tool: Tool,
    writable: bool,
    painted: &'a Rc<RefCell<Painted>>,
    viewer: &'a Viewer,
    cx: &'a Context<'cx, Viewer>,
}

impl<'a, 'cx> Ui<'a, 'cx> {
    fn new(viewer: &'a Viewer, cx: &'a Context<'cx, Viewer>) -> Self {
        Self { chrome: viewer.chrome_text(), tool: viewer.tool, writable: viewer.writable_scene().is_some(),
            painted: &viewer.mod_chrome.painted, viewer, cx }
    }

    fn rail(&self, mods: &[Mod], place: Place, index: usize, width: Pixels) -> impl IntoElement + use<> {
        let horizontal = matches!(place, Place::Top | Place::Bottom | Place::Prompt);
        let rail = div().id(("mod-rail", index)).size_full().flex().gap_2().p(px(style::INSET));
        let rail = if horizontal {
            rail.overflow_x_scroll().restrict_scroll_to_axis()
        } else {
            rail.flex_col().overflow_y_scroll()
        };
        rail.children(panels(mods).filter(|entry| entry.panel().place == place).map(|entry| {
            let panel = div().flex_none();
            let panel = if horizontal {
                panel.w(self.chrome.px(200.).min((width - px(2. * style::INSET)).max(px(0.)))).h_full()
            } else { panel.w_full() };
            self.panel(entry, panel, None)
        }))
    }

    fn panel(&self, entry: PanelRef<'_>, surface: Div, grip: Option<Div>) -> impl IntoElement + use<> {
        let panel = entry.panel();
        let floating = grip.is_some();
        let mut button = 0;
        let mut agents = 0;
        let items = self.items(entry, &panel.items, false, &mut button, &mut agents);
        // A reload under a held pointer or key must not activate the new occupant of an old button ID.
        let generation = Arc::as_ptr(&entry.owner.panels).cast::<Panel>() as usize;
        let mut body = div().id("mod-body").min_h_0().min_w_0().p(px(style::INSET))
            .child(div().id(("mod-generation", generation)).child(items));
        if floating || matches!(panel.place, Place::Top | Place::Bottom | Place::Prompt) {
            body = body.flex_1().overflow_y_scroll().restrict_scroll_to_axis();
        }
        surface.id(SharedString::from(entry.owner.name.clone()))
            .when(floating, |surface| surface.w_full().max_h_full())
            .text_size(self.chrome.px(13.)).line_height(self.chrome.px(18.)).min_w_0().min_h_0().flex().flex_col()
            .child(div().id(("mod-panel", entry.index)).flex_1().min_w_0().min_h_0().flex().flex_col()
                .children(grip.or_else(|| panel.title.as_ref().map(|title| self.heading(title.clone()))))
                .child(body))
    }

    fn heading(&self, title: Arc<str>) -> Div {
        div().flex_none().min_w_0().px(px(style::INSET)).pt(px(2.)).truncate()
            .text_size(self.chrome.px(12.)).text_color(rgb(MUTED)).child(SharedString::from(title))
    }

    fn grip(&self, entry: PanelRef<'_>, id: PanelId, placed: Rc<Cell<[f64; 2]>>, held: bool) -> Div {
        let title = entry.panel().title.as_ref().unwrap_or(&entry.owner.name);
        self.heading(title.clone()).h(self.chrome.px(24.)).border_b_1().border_color(rgb(HAIRLINE))
            .cursor(if held { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
            .on_mouse_down(MouseButton::Left, self.cx.listener(move |viewer, ev: &MouseDownEvent, _, cx| {
                viewer.mod_chrome.front = Some(id.clone());
                viewer.mod_chrome.held = Some(Held { panel: id.clone(), pointer: xy(ev.position), offset: placed.get() });
                cx.stop_propagation();
                cx.notify();
            }))
    }

    fn items(&self, entry: PanelRef<'_>, items: &[Item], row: bool, button: &mut usize, agents: &mut usize) -> Div {
        let group = div().flex().min_w_0().max_w_full().gap(px(style::INSET));
        let group = if row { group.flex_wrap().items_center() } else { group.flex_col().items_start() };
        group.children(items.iter().map(|item| match item {
            Item::Text { text, tone } => {
                let color = match tone { Tone::Normal => INK, Tone::Muted => MUTED, Tone::Accent => ACCENT };
                div().min_w_0().max_w_full().text_color(rgb(color)).child(SharedString::from(text.clone())).into_any_element()
            }
            Item::Button { label, icon, on, press } => {
                let index = *button;
                *button += 1;
                self.button(entry, index, label.clone(), *icon, *on, press).into_any_element()
            }
            Item::Row { items } => self.items(entry, items, true, button, agents).into_any_element(),
            Item::Column { items } => self.items(entry, items, false, button, agents).into_any_element(),
            Item::Rule => div().w_full().h(px(1.)).flex_none().bg(rgb(HAIRLINE)).into_any_element(),
            Item::Agents { prefix, limit } => {
                let list = *agents;
                *agents += 1;
                self.agents(entry, list, prefix.as_deref(), *limit).into_any_element()
            }
        }))
    }

    fn agents(&self, entry: PanelRef<'_>, list: usize, prefix: Option<&str>, limit: u8) -> Div {
        let muted = |label: &'static str| div().text_color(rgb(MUTED)).child(label);
        if !matches!(self.viewer.availability, Availability::Live) || self.viewer.board_tabs.reconnecting() {
            return muted("Board offline");
        }
        let Some(tab) = self.viewer.board_tabs.work().find(|tab| tab.shown) else {
            return muted("No board");
        };
        let mut rows = tab.agents.iter().filter(|agent| prefix.is_none_or(|prefix| agent.title.starts_with(prefix)))
            .take(usize::from(limit)).peekable();
        if rows.peek().is_none() {
            return muted("No matching agents");
        }
        let scope = self.viewer.live_mod_board().filter(|(board, _)| *board == tab.key).map(|(board, scene)| {
            (Rc::new(BoardScope { board: board.clone(), link: self.viewer.link, epoch: scene.epoch, opening: scene.opening.clone() }), scene)
        });
        div().w_full().min_w_0().flex().flex_col().gap_1().children(rows.map(|agent| {
            let (state, color) = match agent.state {
                WorkState::NeedsYou => ("Needs you", STALE),
                WorkState::Failed => ("Failed", ERROR),
                WorkState::Working => ("Working", ACCENT),
                WorkState::Waiting => ("Waiting", MUTED),
                WorkState::Ready => ("Ready", DONE),
                WorkState::Done => ("Done", DONE),
                WorkState::Idle => ("Idle", MUTED),
            };
            let row = div().w_full().min_w_0().h(self.chrome.px(24.)).px(px(6.))
                .flex().items_center().gap_2().justify_between().rounded(style::control())
                .child(div().min_w_0().truncate().child(agent.title.clone()))
                .child(div().flex_none().text_color(rgb(color)).child(state));
            let Some((scope, terminal)) = scope.as_ref().and_then(|(scope, scene)| {
                let id = agent.object.as_ref()?;
                live_local_terminal(scene, id).map(|_| (scope, id.clone()))
            }) else {
                return row.into_any_element();
            };
            let id = SharedString::from(format!(
                "mod-agent\0{list}\0{}\0{}\0{}\0{}\0{terminal}",
                scope.link,
                scope.epoch,
                scope.board.viewport_id(),
                scope.opening.as_deref().unwrap_or(""),
            ));
            let label = SharedString::from(format!("{}, {state}", agent.title));
            let button = row.id(id).cursor_pointer()
                .hover(|row| row.bg(rgb(HIGHLIGHT))).active(|row| row.opacity(0.7));
            let target = Button {
                name: entry.owner.name.clone(),
                generation: entry.owner.generation,
                panels: entry.owner.panels.clone(),
                panel: entry.index,
                target: Target::Agent { list, scope: scope.clone(), terminal },
            };
            self.wire_button(button, label, target).into_any_element()
        }))
    }

    fn button(&self, entry: PanelRef<'_>, index: usize, label: Arc<str>, icon: bool, on: bool, press: &Press) -> impl IntoElement + use<> {
        let action = press.command().and_then(Action::from_id);
        let on = on || action.and_then(|action| app_menu::tool(action, self.writable)) == Some(self.tool);
        let icon = if icon { action.and_then(app_menu::icon) } else { None };
        let id = ("mod-button", index);
        let label = SharedString::from(label);
        let chrome = self.chrome;
        let button = if let Some(icon) = icon {
            style::icon_button(id, icon, on, 24., chrome)
        } else {
            div().id(id).max_w_full().min_w_0().h(chrome.px(24.)).px(px(8.)).flex().items_center()
                .rounded(style::control()).cursor_pointer().text_size(chrome.px(12.))
                .when(on, |button| button.bg(rgb(HIGHLIGHT)))
                .hover(|button| button.bg(rgb(HIGHLIGHT))).active(|button| button.opacity(0.7))
                .child(div().truncate().min_w_0().child(label.clone()))
        };
        let target = Button {
            name: entry.owner.name.clone(),
            generation: entry.owner.generation,
            panels: entry.owner.panels.clone(),
            panel: entry.index,
            target: Target::Press(index),
        };
        self.wire_button(button, label, target)
    }

    fn wire_button(&self, button: Stateful<Div>, label: SharedString, target: Button) -> impl IntoElement + use<> {
        let recorded = target.clone();
        let painted = self.painted.clone();
        button.role(Role::Button).aria_label(label.clone()).tooltip(style::tip(label, Some("F6".into()), self.chrome))
            .child(canvas(|bounds, window, _| {
                let mask = window.content_mask().bounds;
                let edge = bounds.bottom_right();
                let limit = mask.bottom_right();
                (bounds.size.width > px(0.) && bounds.size.height > px(0.)
                    && bounds.origin.x >= mask.origin.x && bounds.origin.y >= mask.origin.y
                    && edge.x <= limit.x && edge.y <= limit.y).then_some(bounds)
            }, move |_, exposed, _, _| {
                if let Some(bounds) = exposed {
                    painted.borrow_mut().buttons.push((recorded, bounds));
                }
            }).absolute().inset_0())
            // A pointer click activates a button without changing any keyboard owner.
            .capture_any_mouse_down(|_, window, _| window.prevent_default())
            .on_click(self.cx.listener(move |viewer, event: &ClickEvent, window, cx| {
                if !viewer.mod_chrome_visible() || viewer.dialogs().into_iter().any(|open| open)
                    || matches!(event, ClickEvent::Keyboard(_))
                {
                    return;
                }
                cx.stop_propagation();
                target.press(viewer, window, cx);
            }))
    }
}

/// The click retains an immutable panel, not a copy of the button's potentially large argument data.
fn button_at<'a>(items: &'a [Item], index: &mut usize) -> Option<&'a Press> {
    for item in items {
        match item {
            Item::Button { press, .. } if *index == 0 => return Some(press),
            Item::Button { .. } => *index -= 1,
            Item::Row { items } | Item::Column { items } => {
                if let Some(press) = button_at(items, index) { return Some(press); }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_docks_preserve_room_for_the_board_and_do_not_overlap() {
        let room = Frame { x: 300., y: 0., w: 760., h: 580. };
        let layout = Layout::new(room, [true; 4], 1.);
        let docks = layout.docks.map(Option::unwrap);
        assert!(layout.board.w >= room.w / 2. && layout.board.h >= room.h / 2.);
        for (index, dock) in docks.into_iter().enumerate() {
            assert!(dock.x >= room.x && dock.y >= room.y);
            assert!(dock.x + dock.w <= room.x + room.w && dock.y + dock.h <= room.y + room.h);
            assert!(!dock.intersects(layout.board));
            assert!(docks[..index].iter().all(|other| !dock.intersects(*other)));
        }
    }

    #[test]
    fn a_small_window_keeps_the_board_instead_of_unusable_docks() {
        let room = Frame { x: 80., y: 0., w: 150., h: 130. };
        let layout = Layout::new(room, [true; 4], 1.);
        assert_eq!(layout.board, room);
        assert!(layout.docks.iter().all(Option::is_none));
    }

    #[test]
    fn a_shrunken_board_clamps_a_moved_panel_without_losing_its_offset() {
        let stored = Some([420., 200.]);
        let small = Frame { x: 180., y: 104., w: 300., h: 260. };
        assert_eq!(float_origin(small, 220., 110., stored, 0, 24., 0.), [260., 254.]);
        let wide = Frame { w: 800., h: 600., ..small };
        assert_eq!(float_origin(wide, 220., 110., stored, 0, 24., 0.), [600., 304.]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn f6_routes_mod_keys_and_tab_still_steps_tiles_after_a_set() {
        use super::super::{Launch, Source, open, tests::{keyboard_scene, viewer_pointer}};
        use gpui::{AnyWindowHandle, Keystroke, KeyUpEvent, PlatformInput, WindowHandle};
        use serde_json::json;
        use std::{fs, time::Duration};

        async fn generation(
            cx: &mut gpui::AsyncApp, handle: WindowHandle<Viewer>, previous: Option<Generation>,
        ) -> Option<Generation> {
            smol::future::or(async {
                loop {
                    let generation = handle.update(cx, |viewer, _, cx| {
                        viewer.shown_mods(cx).first().map(|owner| owner.generation)
                    }).unwrap();
                    if generation.is_some() && generation != previous {
                        return generation;
                    }
                    smol::Timer::after(Duration::from_millis(5)).await;
                }
            }, async {
                smol::Timer::after(Duration::from_secs(3)).await;
                None
            }).await
        }

        let config = tempfile::tempdir().unwrap();
        let mods = config.path().join(easl_desktop::mods::FOLDER);
        fs::create_dir(&mods).unwrap();
        fs::write(mods.join("keys.js"), r#"export default {
            api: 1, state: { folded: false },
            view: ({ folded }) => [{ place: "top", items: folded
                ? [{ type: "text", text: "Folded" }]
                : [{ type: "button", label: "Fold", press: { set: { folded: true } } }] }],
        };"#).unwrap();

        let (done, result) = smol::channel::bounded(1);
        gpui_platform::headless().run(move |cx| {
            let handle = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                open(Launch { source: Source::Reply(Default::default()), board: Some("brd_keys".into()), no_recent: true }, window, cx)
            }).unwrap();
            handle.update(cx, |viewer, window, cx| {
                viewer.updates = None;
                viewer.install(keyboard_scene("brd_keys", Some("open_keys"), json!([
                    {"id":"obj_one", "type":"note", "rev":1, "z":0, "frame":{"x":0,"y":0,"w":160,"h":100}, "props":{}},
                    {"id":"obj_two", "type":"note", "rev":1, "z":1, "frame":{"x":240,"y":0,"w":160,"h":100}, "props":{}},
                ])), viewer.viewport(window));
                viewer.mods_subscription = Some(viewer.start_mods(config.path().to_owned(), cx));
            }).unwrap();
            cx.spawn(async move |cx| {
                let window: AnyWindowHandle = handle.into();
                let key = |cx: &mut gpui::AsyncApp, key| {
                    window.update(cx, |_, window, cx| {
                        window.draw(cx).clear(cx);
                        let keystroke = Keystroke::parse(key).unwrap();
                        let result = window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: keystroke.clone(), is_held: false,
                            native_key_code: None, prefer_character_input: false,
                        }), cx);
                        window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke, native_key_code: None }), cx);
                        result.propagate
                    }).unwrap()
                };
                let selected = |cx: &mut gpui::AsyncApp, id| handle.update(cx, |viewer, window, _| {
                    viewer.keyboard.is_focused(window) && viewer.selection.single() == Some(id)
                }).unwrap();
                let ring = |cx: &mut gpui::AsyncApp| window.update(cx, |view, window, cx| {
                    window.draw(cx).clear(cx);
                    view.downcast::<Viewer>().unwrap().read(cx).mod_chrome.painted.borrow().highlighted.is_some()
                }).unwrap();
                let played = async {
                    let before = generation(cx, handle, None).await.ok_or("mod did not load")?;
                    key(cx, "tab");
                    selected(cx, "obj_one").then_some(()).ok_or("Tab missed the first tile")?;
                    key(cx, "tab");
                    selected(cx, "obj_two").then_some(()).ok_or("Tab missed the second tile")?;
                    key(cx, "shift-tab");
                    (selected(cx, "obj_one") && !ring(cx)).then_some(())
                        .ok_or("Shift+Tab missed the first tile or selected a mod")?;

                    key(cx, "f6");
                    ring(cx).then_some(()).ok_or("F6 did not put a ring on Fold")?;
                    (!key(cx, "enter")).then_some(()).ok_or("Enter missed the painted ring")?;
                    let escaped = !key(cx, "escape");
                    (escaped && !ring(cx)).then_some(()).ok_or("Escape did not exit mod controls")?;
                    key(cx, "f6");
                    cx.update(|cx| viewer_pointer(handle, cx, [2., 2.], true));
                    handle.update(cx, |viewer, _, _| viewer.mod_chrome.key.is_none()).unwrap()
                        .then_some(()).ok_or("a click on the dock did not exit mod controls")?;

                    key(cx, "f6");
                    let space = !key(cx, "space");
                    (space && ring(cx)).then_some(()).ok_or("Space missed the painted ring")?;
                    // A headless window is inactive, so the UI cannot apply a Press result.
                    // Send the same state update to exercise the repaint and dispatch.
                    handle.update(cx, |viewer, _, cx| {
                        viewer.ask_mods(easl_desktop::mods::Ask::Change {
                            name: "keys".into(), generation: before,
                            changes: [("folded".into(), true.into())].into_iter().collect(),
                        }, cx);
                    }).unwrap();
                    generation(cx, handle, Some(before)).await.ok_or("mod did not update")?;
                    key(cx, "tab");
                    (!ring(cx) && selected(cx, "obj_two")).then_some(()).ok_or("Tab did not step the board after Fold")
                }.await;
                drop(config);
                done.try_send(played).unwrap();
                cx.update(|cx| cx.quit());
            }).detach();
        });
        result.try_recv().unwrap().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn agents_rows_jump_to_exact_terminal_and_guard_stale_board_and_mod() {
        use super::super::{
            BODY_ZOOM, Launch, Source, board_tabs::BoardTabs, open,
            tests::{keyboard_scene, viewer_pointer},
        };
        use easl_desktop::{Follower, Link};
        use gpui::{AnyWindowHandle, Keystroke, KeyUpEvent, PlatformInput, WindowHandle};
        use serde_json::json;
        use std::{fs, path::PathBuf, time::Duration};

        async fn wait_mod(
            cx: &mut gpui::AsyncApp,
            handle: WindowHandle<Viewer>,
            ready: impl Fn(&[Mod]) -> bool,
        ) -> Option<Generation> {
            smol::future::or(
                async {
                    loop {
                        let got = handle
                            .update(cx, |viewer, _, cx| {
                                let mods = viewer.shown_mods(cx);
                                ready(&mods).then(|| mods.first().map(|owner| owner.generation)).flatten()
                            })
                            .unwrap();
                        if got.is_some() {
                            return got;
                        }
                        smol::Timer::after(Duration::from_millis(5)).await;
                    }
                },
                async {
                    smol::Timer::after(Duration::from_secs(3)).await;
                    None
                },
            )
            .await
        }

        let config = tempfile::tempdir().unwrap();
        let mods = config.path().join(easl_desktop::mods::FOLDER);
        fs::create_dir(&mods).unwrap();
        fs::write(
            mods.join("herder.js"),
            r#"export default {
                api: 1,
                view: () => [{ place: "left", title: "Agents", items: [{ type: "agents", prefix: "codex-" }] }],
            };"#,
        )
        .unwrap();

        let (done, result) = smol::channel::bounded(1);
        gpui_platform::headless().run(move |cx| {
            let handle = cx
                .open_window(gpui::WindowOptions::default(), |window, cx| {
                    open(
                        Launch {
                            source: Source::Reply(Default::default()),
                            board: Some("brd_agents".into()),
                            no_recent: true,
                        },
                        window,
                        cx,
                    )
                })
                .unwrap();

            let link = Link::Socket(PathBuf::from("/tmp/mod-agents-test.sock"));
            let board_b = BoardKey::new(link.clone(), "brd_other".into());
            let board_a_objects = json!([
                {
                    "id": "obj_codex_1", "type": "terminal", "rev": 1, "z": 0,
                    "frame": {"x": 0, "y": 0, "w": 360, "h": 240},
                    "props": {"name": "codex-1", "agent": {"kind": "codex"}, "lifecycle": {"state": "working"}}
                },
                {
                    "id": "obj_codex_10", "type": "terminal", "rev": 1, "z": 1,
                    "frame": {"x": 2400, "y": 1200, "w": 360, "h": 240},
                    "props": {"name": "codex-10", "agent": {"kind": "codex"}, "lifecycle": {"state": "blocked"}}
                },
                {
                    "id": "obj_other", "type": "terminal", "rev": 1, "z": 2,
                    "frame": {"x": 0, "y": 600, "w": 360, "h": 240},
                    "props": {"name": "other-1", "agent": {"kind": "claude"}, "lifecycle": {"state": "idle"}}
                }
            ]);
            let board_b_objects = json!([
                {
                    "id": "obj_keep_b", "type": "note", "rev": 1, "z": 0,
                    "frame": {"x": 0, "y": 0, "w": 160, "h": 100}, "props": {}
                },
                {
                    "id": "obj_codex_10", "type": "terminal", "rev": 1, "z": 1,
                    "frame": {"x": 1600, "y": 800, "w": 360, "h": 240},
                    "props": {"name": "codex-10", "agent": {"kind": "codex"}, "lifecycle": {"state": "working"}}
                }
            ]);

            let link_for_init = link.clone();
            handle
                .update(cx, |viewer, window, cx| {
                    viewer.updates = None;
                    viewer.board_tabs = BoardTabs::new(None);
                    viewer.live = Some(Follower::new(link_for_init));
                    viewer.scene = None;
                    let mut scene = keyboard_scene("brd_agents", Some("open_a"), board_a_objects.clone());
                    scene.epoch = 1;
                    viewer.install(scene, viewer.viewport(window));
                    viewer.availability = Availability::Live;
                    viewer.mods_subscription = Some(viewer.start_mods(config.path().to_owned(), cx));
                })
                .unwrap();

            cx.spawn(async move |cx| {
                let window: AnyWindowHandle = handle.into();
                let draw = |cx: &mut gpui::AsyncApp| {
                    window.update(cx, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
                };
                let key = |cx: &mut gpui::AsyncApp, key| {
                    window
                        .update(cx, |_, window, cx| {
                            window.draw(cx).clear(cx);
                            let keystroke = Keystroke::parse(key).unwrap();
                            let result = window.dispatch_event(
                                PlatformInput::KeyDown(KeyDownEvent {
                                    keystroke: keystroke.clone(),
                                    is_held: false,
                                    native_key_code: None,
                                    prefer_character_input: false,
                                }),
                                cx,
                            );
                            window.dispatch_event(
                                PlatformInput::KeyUp(KeyUpEvent { keystroke, native_key_code: None }),
                                cx,
                            );
                            result.propagate
                        })
                        .unwrap()
                };
                let painted_agent = |cx: &mut gpui::AsyncApp, terminal_id: &str| {
                    draw(cx);
                    handle
                        .update(cx, |viewer, _, _| {
                            viewer
                                .mod_chrome
                                .painted
                                .borrow()
                                .buttons
                                .iter()
                                .find_map(|(button, bounds)| match &button.target {
                                    Target::Agent { terminal, .. } if terminal.as_ref() == terminal_id => {
                                        let c = bounds.center();
                                        Some((button.clone(), [f64::from(c.x), f64::from(c.y)]))
                                    }
                                    _ => None,
                                })
                        })
                        .unwrap()
                };
                let framed = |cx: &mut gpui::AsyncApp, terminal_id: &str| {
                    handle
                        .update(cx, |viewer, window, _| {
                            let object = viewer.scene.as_ref()?.object(terminal_id)?;
                            let screen = viewer.camera.screen_frame(object.frame);
                            let viewport = viewer.viewport(window);
                            let selected = viewer.selection.single() == Some(terminal_id);
                            let visible = screen.intersects(viewport);
                            let zoomed = viewer.camera.zoom() >= BODY_ZOOM;
                            Some(selected && visible && zoomed)
                        })
                        .unwrap()
                        .unwrap_or(false)
                };

                let played = async {
                    wait_mod(cx, handle, |mods| {
                        mods.first().is_some_and(|owner| owner.on && !owner.panels.is_empty())
                    })
                    .await
                    .ok_or("herder mod did not load")?;

                    let (row_1, pt_1) = painted_agent(cx, "obj_codex_1").ok_or("codex-1 row not painted")?;
                    let (row_10, pt_10) = painted_agent(cx, "obj_codex_10").ok_or("codex-10 row not painted")?;
                    if painted_agent(cx, "obj_other").is_some() {
                        return Err("prefix filter leaked non-matching agent");
                    }

                    // Pointer activation jumps to each exact terminal by ID despite similar names.
                    cx.update(|cx| viewer_pointer(handle, cx, pt_10, true));
                    framed(cx, "obj_codex_10").then_some(()).ok_or("mouse click missed codex-10")?;
                    let center_10 = handle
                        .update(cx, |viewer, _, _| viewer.camera.screen_frame(Frame { x: 0., y: 0., w: 1., h: 1. }))
                        .unwrap();

                    cx.update(|cx| viewer_pointer(handle, cx, pt_1, true));
                    framed(cx, "obj_codex_1").then_some(()).ok_or("mouse click missed codex-1")?;
                    let center_1 = handle
                        .update(cx, |viewer, _, _| viewer.camera.screen_frame(Frame { x: 0., y: 0., w: 1., h: 1. }))
                        .unwrap();
                    if (center_1.x - center_10.x).abs() < 1. && (center_1.y - center_10.y).abs() < 1. {
                        return Err("camera did not move between codex-10 and codex-1");
                    }

                    // F6 keyboard activation cycles painted agent rows and jumps with Enter and Space.
                    key(cx, "f6");
                    draw(cx);
                    key(cx, "down");
                    draw(cx);
                    let ringed = handle
                        .update(cx, |viewer, _, _| {
                            let painted = viewer.mod_chrome.painted.borrow();
                            painted.highlighted.map(|i| match &painted.buttons[i].0.target {
                                Target::Agent { terminal, .. } => terminal.to_string(),
                                Target::Press(_) => String::new(),
                            })
                        })
                        .unwrap();
                    (ringed.as_deref() == Some("obj_codex_10"))
                        .then_some(())
                        .ok_or("F6 + Down did not ring codex-10")?;
                    (!key(cx, "enter")).then_some(()).ok_or("Enter was not consumed by ringed agent row")?;
                    framed(cx, "obj_codex_10").then_some(()).ok_or("F6 Enter missed codex-10")?;
                    handle
                        .update(cx, |viewer, _, _| viewer.mod_chrome.key.is_none())
                        .unwrap()
                        .then_some(())
                        .ok_or("F6 ring stayed active after jumping to terminal")?;

                    key(cx, "f6");
                    draw(cx);
                    (!key(cx, "space")).then_some(()).ok_or("Space was not consumed by ringed agent row")?;
                    framed(cx, "obj_codex_1").then_some(()).ok_or("F6 Space missed codex-1")?;

                    // Stale epoch guard: same board ID reopened with a newer epoch rejects old row.
                    handle
                        .update(cx, |viewer, window, cx| {
                            viewer.scene.as_mut().unwrap().epoch = 2;
                            row_10.press(viewer, window, cx);
                            viewer.selection.single() == Some("obj_codex_1")
                        })
                        .unwrap()
                        .then_some(())
                        .ok_or("stale epoch row navigated")?;

                    // Stale opening token guard.
                    handle
                        .update(cx, |viewer, window, cx| {
                            let scene = viewer.scene.as_mut().unwrap();
                            scene.epoch = 1;
                            scene.opening = Some("open_a_new".into());
                            row_10.press(viewer, window, cx);
                            viewer.selection.single() == Some("obj_codex_1")
                        })
                        .unwrap()
                        .then_some(())
                        .ok_or("stale opening row navigated")?;

                    // Stale active-board / tab guard: switching to board B with same terminal ID never jumps or switches tab.
                    handle
                        .update(cx, |viewer, window, cx| {
                            viewer.scene = None;
                            let mut scene_b = keyboard_scene("brd_other", Some("open_b"), board_b_objects);
                            scene_b.epoch = 1;
                            viewer.install(scene_b, viewer.viewport(window));
                            viewer.selection.select("obj_keep_b");
                            row_10.press(viewer, window, cx);
                            viewer.board_tabs.active_key() == Some(&board_b)
                                && viewer.selection.single() == Some("obj_keep_b")
                        })
                        .unwrap()
                        .then_some(())
                        .ok_or("stale board row jumped on another tab")?;

                    // Restore board A, verify F6 ring clears on epoch change and stale mod generation is rejected.
                    handle
                        .update(cx, |viewer, window, _| {
                            viewer.scene = None;
                            let mut scene_a = keyboard_scene("brd_agents", Some("open_a"), board_a_objects.clone());
                            scene_a.epoch = 1;
                            viewer.install(scene_a, viewer.viewport(window));
                            viewer.selection.select("obj_codex_1");
                        })
                        .unwrap();
                    key(cx, "f6");
                    draw(cx);
                    handle
                        .update(cx, |viewer, _, _| viewer.scene.as_mut().unwrap().epoch = 3)
                        .unwrap();
                    draw(cx);
                    handle
                        .update(cx, |viewer, _, _| viewer.mod_chrome.key.is_none())
                        .unwrap()
                        .then_some(())
                        .ok_or("F6 key did not clear after epoch change")?;

                    // Stale mod generation guard: turning off the mod rejects a previously rendered row.
                    handle
                        .update(cx, |viewer, _, cx| {
                            viewer.scene.as_mut().unwrap().epoch = 1;
                            viewer.ask_mods(
                                easl_desktop::mods::Ask::Turn { name: "herder".into(), on: false },
                                cx,
                            );
                        })
                        .unwrap();
                    wait_mod(cx, handle, |mods| mods.first().is_some_and(|owner| !owner.on))
                        .await
                        .ok_or("mod did not turn off")?;
                    handle
                        .update(cx, |viewer, window, cx| {
                            row_1.press(viewer, window, cx);
                            row_10.press(viewer, window, cx);
                            viewer.selection.single() == Some("obj_codex_1")
                        })
                        .unwrap()
                        .then_some(())
                        .ok_or("stale mod generation row navigated after turn-off")
                }
                .await;

                drop(config);
                done.try_send(played).unwrap();
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        result.try_recv().unwrap().unwrap();
    }

    #[test]
    fn nested_buttons_dispatch_their_own_press_not_the_next_siblings() {
        let panel: Panel = serde_json::from_value(serde_json::json!({
            "place": "left",
            "items": [
                { "type": "row", "items": [
                    { "type": "button", "label": "A", "press": { "command": "a" } },
                    { "type": "column", "items": [
                        { "type": "text", "text": "Heading" },
                        { "type": "button", "label": "B", "press": { "command": "b" } }
                    ] }
                ] },
                { "type": "button", "label": "C", "press": { "command": "c" } }
            ]
        })).unwrap();
        assert_eq!(button_at(&panel.items, &mut 1).and_then(Press::command), Some("b"));
        assert_eq!(button_at(&panel.items, &mut 2).and_then(Press::command), Some("c"));
    }
}
