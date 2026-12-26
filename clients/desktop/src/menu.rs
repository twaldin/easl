//! The one popup menu: its rows, its submenus, where it goes, its keys and its pointer. The app menu, the
//! menus of the bottom bar, the tabs, the work panel and the right button all open one of these.

use super::app_menu::Asked;
use super::canvas_edit::ContentZoom;
use super::drawing_toolbar::{fill_icon, swatch};
use super::edit_here::EditTarget;
use super::icons::{self, Icon};
use super::shortcuts_config::Action;
use super::style::{ROOM, control, sheet};
use super::{ChromeTextSize, HAIRLINE, HIGHLIGHT, INK, MUTED, Viewer, point_at, xy};
use crate::palette::{ERROR, RAISED, rgb};
use crate::settings;
use easl_desktop::{BoardObject, DrawingChange, DrawingColor, Fill};
use gpui::{
    Animation, AnimationExt, AnyElement, Bounds, Context, Div, FontWeight, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollHandle, SharedString, Size, Task, TextRun, Window, canvas, div, ease_out_quint, fill, point,
    prelude::*, px, size,
};
use std::{cell::Cell, rc::Rc, time::{Duration, Instant}};

const ROW: f32 = 28.;
const TITLE: f32 = 26.;
const HEAD: f32 = 48.;
const RULE: Pixels = px(11.);
const PAD: Pixels = px(ROOM);
const MARGIN: Pixels = px(4.);
/// Between the bottom bar and the menu that opens from it.
const GAP: Pixels = px(4.);
/// How much of its menu a submenu covers, so that the pointer crosses no gap.
const LAP: Pixels = px(3.);
/// How far a held button moves before its release picks an item.
const DRAGGED: f32 = 4.;
/// How long the pointer may cross other items on its way into an open submenu.
const CROSSING: Duration = Duration::from_millis(250);
/// The look of a menu that comes up. GPUI skips it where the desktop asks for less motion.
const COMES: Duration = Duration::from_millis(100);

pub(super) type Call = Rc<dyn Fn(&mut Viewer, &mut Window, &mut Context<Viewer>)>;

#[derive(Clone)]
pub(super) enum Does {
    Run(Action),
    /// What it creates goes where the menu was opened.
    Here(Action),
    Zoom(u32),
    Style(DrawingChange),
    EditText,
    EditFile,
    Mention,
    CopyText,
    PasteText,
    OpenPage,
    /// What a changes tile compares with, or none to ask for it.
    Compare(Option<String>),
    Call(Call),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Mark {
    Check,
    Icon(Icon),
    Color(DrawingColor, bool),
    Fill(Fill, bool),
    Line(Action),
}

pub(super) struct Item {
    pub label: SharedString,
    pub key: Option<SharedString>,
    /// Quiet words at the end, in the place of a key.
    pub detail: Option<SharedString>,
    pub mark: Option<Mark>,
    /// It cannot run now.
    pub off: bool,
    /// It deletes or ends something.
    pub ends: bool,
    pub does: Result<Does, Rows>,
}

impl Item {
    pub fn icon(&mut self, icon: Icon) -> &mut Self {
        self.mark = Some(Mark::Icon(icon));
        self
    }

    pub fn check(&mut self, on: bool) -> &mut Self {
        self.mark = on.then_some(Mark::Check);
        self
    }

    pub fn says(&mut self, detail: impl Into<SharedString>) -> &mut Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn only(&mut self, on: bool) -> &mut Self {
        self.off = !on;
        self
    }
}

pub(super) enum Line {
    Item(Item),
    Rule,
    /// What the items below have in common.
    Title(SharedString),
    /// What the whole menu is about, and how that is doing.
    Head { icon: Icon, name: SharedString, state: SharedString, color: u32 },
}

/// A menu's lines.
#[derive(Default)]
pub(super) struct Rows {
    pub lines: Vec<Line>,
    pub width: Pixels,
    pub scroll: ScrollHandle,
}

impl Rows {
    /// Starts another section, unless one has just started.
    pub fn rule(&mut self) {
        if matches!(self.lines.last(), Some(Line::Item(_) | Line::Head { .. })) {
            self.lines.push(Line::Rule);
        }
    }

    pub fn title(&mut self, title: impl Into<SharedString>) {
        self.lines.push(Line::Title(title.into()));
    }

    pub fn add(&mut self, label: impl Into<SharedString>, does: Does) -> &mut Item {
        self.push(label.into(), Ok(does))
    }

    pub fn call(
        &mut self, label: impl Into<SharedString>, call: impl Fn(&mut Viewer, &mut Window, &mut Context<Viewer>) + 'static,
    ) -> &mut Item {
        self.add(label, Does::Call(Rc::new(call)))
    }

    fn push(&mut self, label: SharedString, does: Result<Does, Self>) -> &mut Item {
        self.lines.push(Line::Item(Item { label, key: None, detail: None, mark: None, off: false, ends: false, does }));
        match self.lines.last_mut() {
            Some(Line::Item(item)) => item,
            _ => unreachable!(),
        }
    }

    pub fn run(&mut self, action: Action) -> &mut Item {
        self.add(action.label(), Does::Run(action))
    }

    /// The item of a submenu. One with nothing to choose cannot open.
    pub fn more(&mut self, label: impl Into<SharedString>, mut rows: Self) -> &mut Item {
        rows.end();
        let empty = !rows.items().any(|item| !item.off);
        self.push(label.into(), Err(rows)).only(!empty)
    }

    /// Takes off a rule that nothing follows.
    pub fn end(&mut self) {
        if matches!(self.lines.last(), Some(Line::Rule)) {
            self.lines.pop();
        }
    }

    pub fn items_mut(&mut self) -> impl Iterator<Item = &mut Item> {
        self.lines.iter_mut().filter_map(|line| if let Line::Item(item) = line { Some(item) } else { None })
    }

    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.lines.iter().filter_map(|line| if let Line::Item(item) = line { Some(item) } else { None })
    }

    /// The item of line `row`, if it can be chosen.
    fn item(&self, row: usize) -> Option<&Item> {
        match self.lines.get(row)? {
            Line::Item(item) if !item.off => Some(item),
            _ => None,
        }
    }

    pub fn submenu(&self, row: usize) -> Option<&Self> {
        self.item(row)?.does.as_ref().err()
    }

    /// The next item from `row`, on `down` or up, round the ends.
    pub fn step(&self, row: Option<usize>, down: bool) -> Option<usize> {
        let count = self.lines.len();
        let from = row.unwrap_or(if down { count.checked_sub(1)? } else { 0 });
        (1..=count).map(|by| (from + if down { by } else { count - by }) % count).find(|&row| self.item(row).is_some())
    }

    /// The first item after `row` that starts with `typed`, or `row` itself while a word grows.
    fn typed(&self, row: Option<usize>, typed: &str) -> Option<usize> {
        let count = self.lines.len();
        let from = row.map_or(0, |row| if typed.chars().count() > 1 { row } else { row + 1 });
        (0..count).map(|by| (from + by) % count)
            .find(|&row| self.item(row).is_some_and(|item| item.label.to_lowercase().starts_with(typed)))
    }

    fn top(&self, row: usize, chrome: ChromeTextSize) -> Pixels {
        self.lines[..row].iter().fold(px(0.), |top, line| top + match line {
            Line::Item(_) => chrome.px(ROW),
            Line::Rule => RULE,
            Line::Title(_) => chrome.px(TITLE),
            Line::Head { .. } => chrome.px(HEAD),
        })
    }

    fn size(&self, chrome: ChromeTextSize) -> Size<Pixels> {
        size(self.width, self.top(self.lines.len(), chrome) + PAD * 2.)
    }

    pub fn marked(&self) -> bool {
        self.items().any(|item| item.mark.is_some())
    }
}

/// What a menu opens from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Anchor {
    Pointer(Point<Pixels>),
    /// A button of the bottom bar, whose menu is above it: from its left edge, or up to its right one.
    Above(Bounds<Pixels>, bool),
}

impl Anchor {
    fn at(self) -> Point<Pixels> {
        match self {
            Self::Pointer(at) => at,
            Self::Above(button, _) => button.origin,
        }
    }
}

/// Where a button of the bottom bar is, as it was painted last.
#[derive(Clone, Default)]
pub(super) struct Place(Rc<Cell<Bounds<Pixels>>>);

impl Place {
    pub fn get(&self) -> Bounds<Pixels> {
        self.0.get()
    }

    /// What its button holds to keep it.
    pub fn follow(&self) -> impl IntoElement {
        let place = self.0.clone();
        canvas(move |bounds, _, _| place.set(bounds), |_, (), _, _| {}).absolute().inset_0()
    }
}

pub(super) struct Menu {
    pub rows: Rows,
    pub asked: Asked,
    /// Which menu of the full footer's row it is, for the keys that go to the next one.
    pub bar: Option<usize>,
    /// What Edit Here opens.
    pub file: Option<EditTarget>,
    /// What Mention adds to the prompt.
    pub mention: Option<point_at::Asked>,
    /// Lists it again while it is open, where that can change.
    pub renew: Option<fn(&Viewer) -> Rows>,
    anchor: Anchor,
    /// Where it was opened on the board, where a new tile goes.
    world: [f64; 2],
    /// The cursor in the menu, then in each submenu that shows. All but the last are on the item of the next.
    path: Vec<Option<usize>>,
    pointer: Point<Pixels>,
    /// The button that opened it is still down and has moved.
    dragged: bool,
    crossing: Option<Task<()>>,
    typed: (String, Instant),
}

impl Menu {
    pub fn new(rows: Rows, anchor: Anchor, asked: Asked) -> Self {
        Self {
            rows, asked, anchor, bar: None, file: None, mention: None, renew: None, world: [0.; 2], path: vec![None], pointer: anchor.at(),
            dragged: false, crossing: None, typed: (String::new(), Instant::now()),
        }
    }

    /// Shows `rows` instead, with the cursor on what it was on.
    pub fn replace(&mut self, mut rows: Rows) {
        let name = |rows: &Rows, row: Option<usize>| rows.item(row?).map(|item| item.label.clone());
        let on = name(&self.rows, self.path[0]);
        rows.scroll = self.rows.scroll.clone();
        self.rows = rows;
        if name(&self.rows, self.path[0]) != on {
            let to = (0..self.rows.lines.len()).find(|&row| name(&self.rows, Some(row)) == on);
            self.put(0, to);
        }
    }

    /// The menu at `depth`, which is none but the menu itself at 0.
    fn level(&self, depth: usize) -> Option<&Rows> {
        self.path[..depth].iter().try_fold(&self.rows, |rows, row| rows.submenu((*row)?))
    }

    /// The deepest menu with a cursor, which has the keys.
    fn depth(&self) -> usize {
        self.path.iter().rposition(Option::is_some).unwrap_or(0)
    }

    /// Puts the cursor of the menu at `depth` on `row`, and closes what was open below it.
    fn put(&mut self, depth: usize, row: Option<usize>) {
        self.path.truncate(depth);
        self.path.push(row);
        self.crossing = None;
    }

    /// The first item is under the cursor, as for a menu that a key opened.
    pub fn first(&mut self) {
        self.put(0, self.rows.step(None, true));
    }

    /// Where it and its submenus are in a window of `space`.
    fn places(&self, space: Size<Pixels>, chrome: ChromeTextSize) -> Vec<Bounds<Pixels>> {
        // What opens above a button leaves the bar in sight, and so do its submenus while they fit.
        let floor = match self.anchor {
            Anchor::Pointer(_) => space.height - MARGIN,
            Anchor::Above(button, _) => (button.top() - GAP).max(MARGIN * 2.),
        };
        let fit = |rows: &Rows| {
            let menu = rows.size(chrome);
            size(menu.width.min(space.width - MARGIN * 2.), menu.height.min(floor - MARGIN))
        };
        let inside = |at: Point<Pixels>, menu: Size<Pixels>| {
            Bounds::new(point(at.x.min(space.width - MARGIN - menu.width).max(MARGIN), at.y.min(floor - menu.height).max(MARGIN)), menu)
        };
        let menu = fit(&self.rows);
        let mut last = inside(match self.anchor {
            Anchor::Above(button, right) => {
                point(if right { button.right() - menu.width } else { button.left() }, floor - menu.height)
            }
            Anchor::Pointer(at) => {
                let near = px(1.);
                let x = if at.x + near + menu.width <= space.width - MARGIN { at.x + near } else { at.x - near - menu.width };
                let below = at.y + near + menu.height <= floor || at.y - near - menu.height < MARGIN;
                point(x, if below { at.y + near } else { at.y - near - menu.height })
            }
        }, menu);
        let mut places = vec![last];
        let mut left = false;
        for depth in 1..self.path.len() {
            let (Some(over), Some(rows), Some(row)) = (self.level(depth - 1), self.level(depth), self.path[depth - 1]) else { break };
            let menu = fit(rows);
            let sides = [last.right() - LAP, last.left() + LAP - menu.width];
            let room = [sides[0] + menu.width <= space.width - MARGIN, sides[1] >= MARGIN];
            // One that turned back goes on that way.
            left = if left { room[1] || !room[0] } else { room[1] && !room[0] };
            last = inside(point(sides[usize::from(left)], last.top() + over.top(row, chrome) + over.scroll.offset().y), menu);
            places.push(last);
        }
        places
    }
}

impl Viewer {
    /// Opens `menu` in the place of any other.
    pub(super) fn show_menu(&mut self, mut menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        menu.rows.end();
        if menu.rows.items().next().is_none() {
            return;
        }
        let terminal = menu.asked == Asked::Context
            && self.scene.as_ref().zip(self.selection.single()).is_some_and(|(scene, id)| scene.terminal(id).is_some());
        self.measure(&mut menu.rows, terminal, window);
        menu.world = self.camera.world(xy(menu.anchor.at()));
        self.keyboard.focus(window, cx);
        self.here.take();
        self.menu = Some(menu);
        self.menus_shown += 1;
        cx.notify();
    }

    /// Whether the open menu is the one of `button`, which is lit then.
    pub(super) fn menu_is_from(&self, button: &Place) -> bool {
        self.menu.as_ref().is_some_and(|menu| matches!(menu.anchor, Anchor::Above(at, _) if at.bottom_right() == button.get().bottom_right()))
    }

    /// Whether a menu of the window is open, and not one of what is on the board.
    pub(super) fn bar_menu_open(&self) -> bool {
        self.menu.as_ref().is_some_and(|menu| menu.asked != Asked::Context)
    }

    pub(super) fn close_menu(&mut self) -> bool {
        self.menu.take().is_some()
    }

    /// Fills in the keys, and the width that the widest line needs.
    pub(super) fn measure(&self, rows: &mut Rows, terminal: bool, window: &Window) {
        let chrome = self.chrome_text();
        let width = |label: &SharedString, at: f32| {
            let run = TextRun {
                len: label.len(), font: gpui::font(settings::ui_font()), color: gpui::black(),
                background_color: None, underline: None, strikethrough: None,
            };
            window.text_system().layout_line(label, chrome.px(at), &[run], None).width.ceil()
        };
        let marks = if rows.marked() { chrome.px(24.) } else { px(0.) };
        let mut widest = chrome.px(184.);
        for line in &mut rows.lines {
            widest = widest.max(match line {
                Line::Rule => px(0.),
                Line::Title(title) => width(title, 12.),
                // Medium letters are a little wider than those that were measured.
                Line::Head { name, state, .. } => chrome.px(58.) + (width(name, 13.) * 1.05).max(width(state, 12.)),
                Line::Item(item) => {
                    match &mut item.does {
                        Ok(does) => item.key = item.key.take().or_else(|| self.item_key(does, terminal)),
                        Err(rows) => self.measure(rows, terminal, window),
                    }
                    let after = match (item.detail.as_ref().or(item.key.as_ref()), &item.does) {
                        (Some(end), _) => chrome.px(28.) + width(end, 12.),
                        (None, Err(_)) => chrome.px(28.),
                        _ => px(0.),
                    };
                    marks + width(&item.label, 13.) + after
                }
            });
        }
        rows.width = widest.min(chrome.px(400.)) + PAD * 2. + px(18.);
    }

    fn item_key(&self, does: &Does, terminal: bool) -> Option<SharedString> {
        let action = match does {
            Does::Run(Action::Inspect) if self.shortcuts.is_default(Action::Inspect) => return Some("I".into()),
            Does::Run(action) | Does::Here(action) => *action,
            Does::Zoom(1000) => Action::ResetContentZoom,
            Does::EditFile => Action::EditHere,
            Does::Mention => Action::MentionCurrent,
            Does::EditText => return Some("E".into()),
            Does::CopyText | Does::PasteText if terminal => {
                let name = if matches!(does, Does::CopyText) { "C" } else { "V" };
                return Some(format!("{}{name}", if cfg!(target_os = "macos") { "⌘" } else { "Ctrl+Shift+" }).into());
            }
            Does::CopyText => Action::Copy,
            Does::Zoom(_) | Does::Style(_) | Does::PasteText | Does::OpenPage | Does::Compare(_) | Does::Call(_) => return None,
        };
        self.shortcuts.display(action).map(Into::into)
    }

    pub(super) fn menu_key(&mut self, key: &Keystroke, held: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.menu else { return };
        if key.modifiers.control || key.modifiers.alt || key.modifiers.platform {
            return;
        }
        cx.notify();
        menu.crossing = None;
        // Space runs an item, but in the middle of a word it is part of the name.
        let now = Instant::now();
        let word = now.duration_since(menu.typed.1) < Duration::from_secs(1) && !menu.typed.0.is_empty();
        let spaced = word && key.key == "space";
        if !word || !spaced && key.key.chars().count() > 1 {
            menu.typed.0.clear();
        }
        let depth = menu.depth();
        let cursor = menu.path[depth];
        let Some(rows) = menu.level(depth) else { return };
        let to = match key.key.as_str() {
            "escape" | "left" if depth > 0 => return menu.path.truncate(depth),
            "escape" | "menu" | "f10" if !held => {
                self.menu = None;
                return;
            }
            "down" => rows.step(cursor, true),
            "up" => rows.step(cursor, false),
            "home" => rows.step(None, true),
            "end" => rows.step(None, false),
            name @ ("enter" | "space" | "right" | "left") if !spaced => {
                let first = cursor.and_then(|cursor| rows.submenu(cursor)).map(|sub| sub.step(None, true));
                match (first, cursor) {
                    (Some(first), _) if name != "left" => {
                        menu.path.truncate(depth + 1);
                        menu.path.push(first);
                    }
                    _ if matches!(name, "left" | "right") => {
                        if let Some(bar) = menu.bar {
                            self.open_bar_menu(bar, name == "right", window, cx);
                        }
                    }
                    (_, Some(cursor)) if !held => self.choose(depth, cursor, window, cx),
                    _ => {}
                }
                return;
            }
            name => {
                let typed = if spaced { " ".to_owned() } else { key.key_char.as_deref().unwrap_or(name).to_lowercase() };
                if typed.chars().count() != 1 {
                    return;
                }
                // The same letter again goes to the next item with it.
                if menu.typed.0 == typed {
                    menu.typed.0.clear();
                }
                menu.typed.0.push_str(&typed);
                menu.typed.1 = now;
                menu.level(depth).and_then(|rows| rows.typed(cursor, &menu.typed.0))
            }
        };
        let Some(to) = to else { return };
        if let Some(rows) = menu.level(depth) {
            rows.scroll.scroll_to_item(to);
        }
        menu.put(depth, Some(to));
    }

    /// The pointer moved over a line. On its way into an open submenu it may cross others.
    fn hover_item(&mut self, depth: usize, row: usize, at: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let chrome = self.chrome_text();
        let Some(menu) = &mut self.menu else { return };
        let moved = at - std::mem::replace(&mut menu.pointer, at);
        let from = at - menu.anchor.at();
        menu.dragged |= f32::from(from.x).hypot(f32::from(from.y)) > DRAGGED;
        if menu.path.len() > depth + 1 && menu.path[depth] != Some(row) {
            let places = menu.places(window.viewport_size(), chrome);
            let right = places.get(depth).zip(places.get(depth + 1)).is_some_and(|(menu, sub)| sub.left() > menu.left());
            let toward = if right { moved.x } else { -moved.x };
            if toward > px(0.) && moved.y.abs() < toward * 3. {
                if menu.crossing.is_none() {
                    menu.crossing = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(CROSSING).await;
                        let _ = this.update(cx, |viewer, cx| viewer.point_at(depth, row, cx));
                    }));
                }
                return;
            }
        }
        self.point_at(depth, row, cx);
    }

    fn point_at(&mut self, depth: usize, row: usize, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.menu else { return };
        menu.crossing = None;
        let Some(rows) = menu.level(depth) else { return };
        let to = rows.item(row).map(|_| row);
        let opens = rows.submenu(row).is_some();
        if menu.path.get(depth) == Some(&to) && (menu.path.len() > depth + 1) == opens {
            return;
        }
        menu.put(depth, to);
        if opens {
            menu.path.push(None);
        }
        cx.notify();
    }

    fn choose(&mut self, depth: usize, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let does = self.menu.as_ref().and_then(|menu| menu.level(depth)).and_then(|rows| rows.item(row)).map(|item| item.does.as_ref());
        let Some(Ok(does)) = does else { return };
        let does = does.clone();
        let menu = self.menu.take().unwrap();
        cx.notify();
        let object = self.scene.as_ref().zip(self.selection.single()).and_then(|(scene, id)| scene.object(id));
        match does {
            Does::Run(action) => self.dispatch_action(action, menu.asked, window, cx),
            Does::Here(action) => {
                self.here.set(Some(menu.world));
                self.dispatch_action(action, menu.asked, window, cx);
            }
            Does::Zoom(level) => self.zoom_content(ContentZoom::To(level)),
            Does::Style(change) => self.choose_drawing_style(change, window, cx),
            Does::EditText => self.edit_selected(window, cx),
            Does::EditFile => {
                if let Some(file) = menu.file {
                    self.edit_here(file, window, cx);
                }
            }
            Does::Mention => {
                if let Some(mention) = menu.mention {
                    self.mention(mention, cx);
                }
            }
            Does::CopyText => {
                if let Some(text) = object.and_then(|object| self.selected_text(object)) {
                    crate::clipboard::write(cx, text).detach();
                }
            }
            Does::PasteText => {
                if let Some(object) = object.filter(|_| self.terminals.typing().is_none()) {
                    self.terminals.focus_ready(&object.id, self.camera.zoom());
                }
                self.paste_terminal_clipboard(cx);
            }
            Does::OpenPage => {
                if let Some(url) = object.and_then(BoardObject::full_text).filter(|url| super::context_menu::web(url)) {
                    cx.open_url(url);
                }
            }
            Does::Compare(base) => {
                let Some(id) = object.map(|object| object.id.clone()) else { return };
                match base {
                    Some(base) => self.compare_with(&id, &base),
                    None => self.review_branch(Some(id), window, cx),
                }
            }
            Does::Call(call) => call(self, window, cx),
        }
    }

    pub(super) fn menu_layer(&self, window: &Window, cx: &Context<Self>) -> Option<Div> {
        let menu = self.menu.as_ref()?;
        let chrome = self.chrome_text();
        let close = |viewer: &mut Self, cx: &mut Context<Self>| {
            viewer.menu = None;
            cx.notify();
        };
        let places = menu.places(window.viewport_size(), chrome);
        let panels = places.into_iter().enumerate().filter_map(|(depth, bounds)| {
            let panel = panel(menu.level(depth)?, menu.path[depth], bounds, depth, chrome, cx);
            // Each menu, and each submenu of it, comes up once.
            let id = SharedString::from(format!("menu-{}-{depth}-{:?}", self.menus_shown, &menu.path[..depth]));
            let rises = if depth == 0 && matches!(menu.anchor, Anchor::Above(..)) { px(4.) } else { px(0.) };
            Some(panel.with_animation(id, Animation::new(COMES).with_easing(ease_out_quint()), move |panel, at| {
                panel.opacity(at).mt(rises * (1. - at))
            }))
        });
        Some(div().absolute().inset_0().occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                // The press only closes the menu, also as the first of a double click.
                viewer.overlay_click = true;
                close(viewer, cx);
                cx.stop_propagation();
            }))
            .on_mouse_down(MouseButton::Middle, cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                close(viewer, cx);
                cx.stop_propagation();
            }))
            // The window's own handler then opens the menu of what is under this press.
            .on_mouse_down(MouseButton::Right, cx.listener(move |viewer, _: &MouseDownEvent, _, cx| close(viewer, cx)))
            .on_mouse_up(MouseButton::Right, cx.listener(|viewer, _: &MouseUpEvent, _, _| {
                if let Some(menu) = &mut viewer.menu {
                    menu.dragged = false;
                }
            }))
            .children(panels))
    }
}

fn panel(rows: &Rows, cursor: Option<usize>, bounds: Bounds<Pixels>, depth: usize, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
    let marks = rows.marked();
    let list = div().id(("menu", depth)).size_full().overflow_y_scroll().track_scroll(&rows.scroll)
        .px(PAD - px(1.)).text_size(chrome.px(13.))
        .children(rows.lines.iter().enumerate().map(|(row, line)| {
            let item = match line {
                Line::Item(item) => item,
                Line::Rule => {
                    return div().flex_none().h(RULE).px_2().flex().items_center().child(div().w_full().h(px(1.)).bg(rgb(HAIRLINE)));
                }
                Line::Title(title) => {
                    return div().flex_none().h(chrome.px(TITLE)).px(px(8.)).flex().items_center()
                        .text_size(chrome.px(12.)).text_color(rgb(MUTED)).child(div().truncate().child(title.clone()));
                }
                Line::Head { icon, name, state, color } => return head(*icon, name, state, *color, chrome),
            };
            let quiet = if item.ends { ERROR } else { MUTED };
            div().flex_none().h(chrome.px(ROW)).px(px(8.)).flex().items_center().rounded(control())
                .when(cursor == Some(row), |line| line.bg(rgb(HIGHLIGHT)))
                .when(item.ends, |line| line.text_color(rgb(ERROR)))
                .when(item.off, |line| line.opacity(0.4))
                .when(marks, |line| line.child(div().flex_none().w(chrome.px(24.)).h(chrome.px(16.))
                    .children(item.mark.map(|mark| marked(mark, quiet, chrome.px(16.))))))
                .child(div().flex_1().min_w_0().truncate().child(item.label.clone()))
                .children(item.detail.clone().or(item.key.clone()).map(|end| {
                    div().flex_none().pl_3().max_w(gpui::relative(0.6)).truncate().text_size(chrome.px(12.)).text_color(rgb(MUTED)).child(end)
                }))
                .when(item.does.is_err(), |line| line.child(icons::RIGHT.draw(chrome.px(16.), MUTED)))
                .on_mouse_move(cx.listener(move |viewer, event: &MouseMoveEvent, window, cx| {
                    viewer.hover_item(depth, row, event.position, window, cx);
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(move |viewer, _: &MouseUpEvent, window, cx| {
                    viewer.choose(depth, row, window, cx);
                }))
                .on_mouse_up(MouseButton::Right, cx.listener(move |viewer, _: &MouseUpEvent, window, cx| {
                    if viewer.menu.as_ref().is_some_and(|menu| menu.dragged) {
                        viewer.choose(depth, row, window, cx);
                    }
                }))
        }));
    sheet(div()).absolute().left(bounds.left()).top(bounds.top()).w(bounds.size.width).h(bounds.size.height).py(PAD - px(1.))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_: &MouseDownEvent, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Middle, |_: &MouseDownEvent, _, cx| cx.stop_propagation())
        .child(list)
        .when(rows.size(chrome).height > bounds.size.height, |panel| {
            panel.child(div().absolute().right(px(2.)).top(PAD).bottom(PAD).w(px(3.)).child(super::app_menu::scroll_cue(rows.scroll.clone())))
        })
}

fn head(icon: Icon, name: &SharedString, state: &SharedString, color: u32, chrome: ChromeTextSize) -> Div {
    div().flex_none().h(chrome.px(HEAD)).px(px(8.)).flex().items_center().gap(chrome.px(10.))
        .child(div().flex_none().size(chrome.px(32.)).flex().items_center().justify_center().rounded(control()).bg(rgb(RAISED))
            .child(icon.draw(chrome.px(18.), INK)))
        .child(div().flex_1().min_w_0()
            .child(div().truncate().font_weight(FontWeight::MEDIUM).line_height(chrome.px(18.)).child(name.clone()))
            .child(div().flex().items_center().gap(px(6.)).text_size(chrome.px(12.)).line_height(chrome.px(16.)).text_color(rgb(MUTED))
                .child(div().flex_none().size(px(6.)).rounded_full().bg(rgb(color)))
                .child(div().min_w_0().truncate().child(state.clone()))))
}

fn marked(mark: Mark, quiet: u32, side: Pixels) -> AnyElement {
    match mark {
        Mark::Check => icons::CHECK.draw(side, INK).into_any_element(),
        Mark::Icon(icon) => icon.draw(side, quiet).into_any_element(),
        Mark::Color(color, now) => swatch(color, now, side).into_any_element(),
        Mark::Fill(fill, now) => fill_icon(fill).draw(side, if now { INK } else { MUTED }).into_any_element(),
        Mark::Line(action) => div().size(side).p(px(1.)).child(arrange_glyph(action)).into_any_element(),
    }
}

/// Two bars against the line they align to, or one bar between two lines.
fn arrange_glyph(action: Action) -> impl IntoElement {
    use Action::*;
    const LONG: f32 = 0.7;
    const SHORT: f32 = 0.42;
    let across = matches!(action, AlignTop | AlignMiddle | AlignBottom | DistributeVertically);
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        // `[along, across, length, thickness]` of the axis it moves things on.
        let mut bar = |[x, y, w, h]: [f32; 4]| {
            let [x, y, w, h] = if across { [y, x, h, w] } else { [x, y, w, h] };
            let side = bounds.size.width;
            let snap = |value: Pixels| px(f32::from(value).round());
            let origin = bounds.origin + point(snap(side * x), snap(side * y));
            window.paint_quad(fill(Bounds::new(origin, size(snap(side * w).max(px(1.)), snap(side * h).max(px(1.)))), rgb(MUTED)));
        };
        let line = |x| [x, 0., 0.07, 1.];
        if matches!(action, DistributeHorizontally | DistributeVertically) {
            return [line(0.), line(0.93), [0.36, 0.2, 0.28, 0.6]].into_iter().for_each(&mut bar);
        }
        let (at, long, short) = match action {
            AlignLeft | AlignTop => (0., 0.2, 0.2),
            AlignCenter | AlignMiddle => (0.465, (1. - LONG) / 2., (1. - SHORT) / 2.),
            _ => (0.93, 0.8 - LONG, 0.8 - SHORT),
        };
        [line(at), [long, 0.2, LONG, 0.22], [short, 0.58, SHORT, 0.22]].into_iter().for_each(bar);
    }).size_full()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(labels: &[&'static str]) -> Rows {
        let mut rows = Rows { width: px(220.), ..Rows::default() };
        for &label in labels {
            match label {
                "-" => rows.rule(),
                label => drop(rows.add(label, Does::Run(Action::Copy)).only(!label.starts_with("off"))),
            }
        }
        rows
    }

    #[test]
    fn keys_skip_rules_and_what_cannot_run_go_round_and_find_items_by_what_is_typed() {
        let rows = rows(&["New Note", "New HTML Tile", "-", "off", "Paste", "Zoom"]);
        assert_eq!(rows.step(None, true), Some(0));
        assert_eq!(rows.step(Some(0), false), Some(5));
        assert_eq!(rows.step(Some(5), true), Some(0));
        assert_eq!(rows.step(Some(1), true), Some(4));
        assert_eq!(rows.typed(None, "p"), Some(4));
        assert_eq!(rows.typed(None, "o"), None);
        // Again: the next with that letter. More letters: the same item while it still fits.
        assert_eq!(rows.typed(Some(0), "n"), Some(1));
        assert_eq!(rows.typed(Some(0), "new h"), Some(1));
        assert_eq!(rows.typed(Some(0), "x"), None);
    }

    #[test]
    fn a_menu_and_its_submenus_stay_in_the_window_and_leave_the_one_that_they_open_from_in_sight() {
        let chrome = ChromeTextSize::default();
        let space = size(px(900.), px(560.));
        let button = |x: f32, y: f32| Bounds::new(point(px(x), px(y)), size(px(60.), px(24.)));
        let anchors = [(10., 10.), (890., 550.), (400., 250.), (500., 0.), (0., 559.)].map(|(x, y)| Anchor::Pointer(point(px(x), px(y))))
            .into_iter().chain([Anchor::Above(button(4., 532.), false), Anchor::Above(button(830., 532.), true)]);
        for anchor in anchors {
            let mut inner = rows(&["Align", "Distribute"]);
            inner.more("Last", rows(&["One", "Two", "Three"]));
            let mut all = rows(&["Copy", "Paste", "-", "Delete", "Group", "Inspect", "Zoom", "Find", "Mention", "Undo", "Redo"]);
            all.more("More", inner);
            // `more` keeps the width that `measure` gave.
            let mut menu = Menu::new(all, anchor, Asked::Menu);
            menu.path = vec![Some(11), Some(2), None];
            let places = menu.places(space, chrome);
            assert_eq!(places.len(), 3);
            for bounds in &places {
                assert!(bounds.left() >= px(0.) && bounds.top() >= px(0.), "{anchor:?} {bounds:?}");
                assert!(bounds.right() <= space.width && bounds.bottom() <= space.height, "{anchor:?} {bounds:?}");
            }
            for pair in places.windows(2) {
                let (one, other) = (pair[0], pair[1]);
                assert!(other.left() >= one.right() - px(4.) || other.right() <= one.left() + px(4.), "{anchor:?} {places:?}");
            }
            if let Anchor::Above(button, _) = anchor {
                assert!(places.iter().all(|bounds| bounds.bottom() < button.top()));
            }
        }
        // Where there is too little room above its button the menu scrolls.
        let menu = Menu::new(rows(&["Copy", "Paste", "Delete", "Group"]), Anchor::Above(button(4., 92.), false), Asked::Menu);
        let low = menu.places(size(px(900.), px(120.)), chrome)[0];
        assert!(low.top() >= px(0.) && low.bottom() < px(92.) && low.size.height < menu.rows.size(chrome).height);
    }
}
