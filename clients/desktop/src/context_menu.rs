//! The menus of the right button and the Menu key: on the empty board, one tile, several, a group
//! or a drawing. An item that cannot apply is left out, and every item runs a command that a key
//! or another menu also runs.

use super::app_menu::Asked;
use super::canvas_edit::{ContentZoom, GroupCommand};
use super::drawing_toolbar::{SWATCHES, fill_icon, swatch};
use super::icons;
use super::style::{control, floating};
use super::edit_here::EditTarget;
use super::shortcuts_config::Action;
use super::{CanvasHit, ChromeTextSize, HAIRLINE, HIGHLIGHT, INK, MUTED, TILE_HEADER, Tool, Viewer, center, pixels, xy};
use crate::palette::rgb;
use crate::settings;
use easl_desktop::{Arrow, BoardObject, DrawingChange, DrawingColor, Fill, Kind, Shape, ShapeKind};
use gpui::{
    AnyElement, Bounds, Context, Div, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, ScrollHandle, SharedString, Size, Task, TextRun, Window, canvas, div, fill, point,
    prelude::*, px, size,
};
use std::time::{Duration, Instant};

const RULE: Pixels = px(9.);
const PAD: Pixels = px(5.);
const MARGIN: Pixels = px(4.);
/// How far a held right button moves before its release picks an item.
const DRAGGED: f32 = 4.;
/// How long the pointer may cross other items on its way into an open submenu.
const CROSSING: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, PartialEq)]
enum Does {
    Run(Action),
    /// What it creates goes where the menu was opened.
    Here(Action),
    Zoom(u32),
    /// The board's zoom, in percent.
    Board(u32),
    Style(DrawingChange),
    EditText,
    EditFile,
    CopyText,
    PasteText,
    OpenPage,
    /// What a changes tile compares with, or none to ask for it.
    Compare(Option<String>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    Check,
    Color(DrawingColor, bool),
    Fill(Fill, bool),
    Line(Action),
}

struct Item {
    label: SharedString,
    key: Option<SharedString>,
    mark: Option<Mark>,
    does: Result<Does, Rows>,
}

/// A menu's items, with None for a rule between two of them.
#[derive(Default)]
struct Rows {
    items: Vec<Option<Item>>,
    width: Pixels,
    scroll: ScrollHandle,
}

impl Rows {
    fn rule(&mut self) {
        if self.items.last().is_some_and(Option::is_some) {
            self.items.push(None);
        }
    }

    fn add(&mut self, label: impl Into<SharedString>, does: Does) -> &mut Item {
        self.push(label.into(), Ok(does))
    }

    fn push(&mut self, label: SharedString, does: Result<Does, Self>) -> &mut Item {
        self.items.push(Some(Item { label, key: None, mark: None, does }));
        self.items.last_mut().unwrap().as_mut().unwrap()
    }

    fn run(&mut self, action: Action) {
        self.add(action.label(), Does::Run(action));
    }

    fn more(&mut self, label: &'static str, rows: Self) {
        if !rows.items.is_empty() {
            self.push(label.into(), Err(rows));
        }
    }

    fn item(&self, row: usize) -> Option<&Item> {
        self.items.get(row)?.as_ref()
    }

    fn submenu(&self, row: usize) -> Option<&Self> {
        self.item(row)?.does.as_ref().err()
    }

    /// The next item from `row`, on `down` or up, round the ends.
    fn step(&self, row: Option<usize>, down: bool) -> Option<usize> {
        let count = self.items.len();
        let from = row.unwrap_or(if down { count.checked_sub(1)? } else { 0 });
        (1..=count).map(|by| (from + if down { by } else { count - by }) % count).find(|&row| self.item(row).is_some())
    }

    /// The first item after `row` that starts with `typed`, or `row` itself while a word grows.
    fn typed(&self, row: Option<usize>, typed: &str) -> Option<usize> {
        let count = self.items.len();
        let from = row.map_or(0, |row| if typed.chars().count() > 1 { row } else { row + 1 });
        (0..count).map(|by| (from + by) % count)
            .find(|&row| self.item(row).is_some_and(|item| item.label.to_lowercase().starts_with(typed)))
    }

    fn top(&self, row: usize, chrome: ChromeTextSize) -> Pixels {
        self.items[..row].iter().fold(px(0.), |top, item| top + if item.is_some() { row_height(chrome) } else { RULE })
    }

    fn size(&self, chrome: ChromeTextSize) -> Size<Pixels> {
        size(self.width, self.top(self.items.len(), chrome) + PAD * 2.)
    }
}

fn row_height(chrome: ChromeTextSize) -> Pixels {
    chrome.px(26.)
}

/// What the items depend on.
#[derive(Default)]
struct Facts<'a> {
    selected: Vec<&'a BoardObject>,
    /// The board has something to select.
    objects: bool,
    /// The host answers.
    live: bool,
    editable: bool,
    /// The one selected tile has the keys.
    inside: bool,
    /// It has selected text.
    text: bool,
    /// Edit Here has a file and a line.
    file: bool,
    /// Some of the selection can be copied.
    copies: bool,
    /// It can be grouped.
    groups: bool,
    /// How many independent objects Align and Distribute would move.
    movable: usize,
    /// This window's picture can be read.
    pictures: bool,
    entered: bool,
    attention: bool,
    /// The branch that a changes tile's branch goes into.
    default_branch: Option<&'a str>,
}

fn drawn_as(object: &BoardObject) -> (Option<&Shape>, Option<&Arrow>) {
    (object.shape(), object.arrow())
}

fn menu(facts: &Facts<'_>) -> Rows {
    use Action::*;
    let mut rows = Rows::default();
    let editable = facts.editable;
    if facts.selected.is_empty() {
        if editable {
            for (label, action) in [
                ("New Terminal Here", NewTerminal), ("New Note Here", NewNote),
                ("New Browser Tile Here…", NewBrowser), ("New HTML Tile Here", NewHtml),
            ] {
                rows.add(label, Does::Here(action));
            }
            rows.rule();
            rows.add(Paste.label(), Does::Here(Paste));
            rows.add(OpenFileAsCode.label(), Does::Here(OpenFileAsCode));
            rows.run(ReviewChanges);
            rows.rule();
        }
        if facts.objects {
            rows.run(SelectAll);
            rows.run(ZoomFit);
        }
        for (shown, action) in [(facts.entered, ExitGroup), (facts.attention, ClearAttention)] {
            if shown {
                rows.run(action);
            }
        }
        return rows;
    }

    if let [object] = facts.selected[..] {
        single(&mut rows, facts, object);
        rows.rule();
    }
    if !facts.selected.iter().any(|object| object.archived()) {
        rows.run(MentionCurrent);
        rows.rule();
    }
    if facts.copies && facts.live {
        rows.run(Copy);
        if editable {
            rows.add("Duplicate", Does::Run(Duplicate));
        }
        rows.rule();
    }
    if editable {
        rows.run(BringToFront);
        rows.run(SendToBack);
        if facts.groups {
            rows.run(Group);
        }
        if facts.selected.len() > 1 && facts.selected.iter().any(|object| object.kind == Kind::Group) {
            rows.run(Ungroup);
        }
        rows.more("Align", arrangements(facts.movable));
        rows.rule();
        rows.more("Content Zoom", zooms(&facts.selected));
        styles(&mut rows, &facts.selected);
        rows.rule();
    }
    if facts.pictures && facts.selected.iter().any(|object| object.drawable_frame().is_some()) {
        rows.run(CopyAsImage);
        rows.run(SaveAsPng);
        rows.rule();
    }
    rows.run(Inspect);
    rows.add(if facts.selected.len() == 1 { "Copy Object ID" } else { "Copy Object IDs" }, Does::Run(CopyObjectIDs));
    if editable {
        match facts.selected.len() {
            1 => drop(rows.add("Delete", Does::Run(Delete))),
            count => drop(rows.add(format!("Delete {count} Objects"), Does::Run(Delete))),
        }
    }
    rows
}

/// What only this kind of object has.
fn single(rows: &mut Rows, facts: &Facts<'_>, object: &BoardObject) {
    use Action::*;
    let Facts { editable, live, .. } = *facts;
    if facts.file && editable {
        rows.add(EditHere.label(), Does::EditFile);
    }
    if facts.text {
        rows.add(if object.kind == Kind::Terminal { "Copy" } else { "Copy Text" }, Does::CopyText);
    }
    match object.kind {
        Kind::Code if editable => {
            rows.rule();
            for action in [GoToDefinition, FindReferences, ShowOutline] {
                rows.run(action);
            }
        }
        Kind::Terminal => {
            if facts.inside && live {
                rows.add("Paste", Does::PasteText);
            }
            if editable {
                rows.rule();
                let follow = rows.add(FollowFiles.label(), Does::Run(FollowFiles));
                follow.mark = object.terminal_follows.then_some(Mark::Check);
            }
        }
        Kind::Note => {
            if editable {
                rows.add("Edit", Does::EditText);
            }
            if live {
                rows.rule();
                rows.add("Copy as Markdown", Does::Run(CopyNoteMarkdown));
                rows.add("Save as Markdown…", Does::Run(SaveNoteMarkdown));
            }
        }
        Kind::Browser => {
            if live {
                rows.run(ReloadPage);
                rows.add("Edit Address", Does::Run(Address));
            }
            if object.full_text().is_some_and(web) {
                rows.add("Open in Browser", Does::OpenPage);
            }
        }
        Kind::Group => {
            rows.run(EnterGroup);
            if editable {
                rows.add("Rename", Does::EditText);
                rows.run(Ungroup);
            }
        }
        Kind::Changes if editable => rows.more("Compare With", compared(object, facts.default_branch)),
        Kind::Shape if editable && super::note_editor::holds_text(object) => {
            rows.add("Edit Text", Does::EditText);
        }
        Kind::Arrow if editable => {
            rows.add("Edit Label", Does::EditText);
        }
        _ => {}
    }
    if facts.inside {
        rows.rule();
        rows.run(LeaveTile);
    }
}

/// What a changes tile can be compared with.
fn compared(object: &BoardObject, default_branch: Option<&str>) -> Rows {
    let mut rows = Rows::default();
    let Some(comparison) = object.comparison.as_deref() else { return rows };
    let base = if comparison.base.eq_ignore_ascii_case("head") { "HEAD" } else { comparison.base.as_str() };
    let mut add = |label: String, to: &str| {
        rows.add(label, Does::Compare(Some(to.to_owned()))).mark = (base == to).then_some(Mark::Check);
    };
    // Two commits have nothing uncommitted.
    if comparison.head.is_empty() {
        add("Uncommitted Changes".into(), "HEAD");
    }
    add(format!("Branch vs {}", default_branch.unwrap_or("Default Branch")), "merge-base");
    if !matches!(base, "HEAD" | "merge-base") {
        add(format!("vs {base}"), base);
    }
    rows.rule();
    rows.add("Commit or Ref…", Does::Compare(None));
    rows
}

fn web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

fn arrangements(movable: usize) -> Rows {
    use Action::*;
    let mut rows = Rows::default();
    let mut add = |label: &'static str, action| rows.add(label, Does::Run(action)).mark = Some(Mark::Line(action));
    if movable >= 2 {
        for (label, action) in [
            ("Left", AlignLeft), ("Center", AlignCenter), ("Right", AlignRight),
            ("Top", AlignTop), ("Middle", AlignMiddle), ("Bottom", AlignBottom),
        ] {
            add(label, action);
        }
    }
    if movable >= 3 {
        add("Distribute Horizontally", DistributeHorizontally);
        add("Distribute Vertically", DistributeVertically);
        rows.items.insert(6, None);
    }
    rows
}

fn zooms(selected: &[&BoardObject]) -> Rows {
    let mut rows = Rows::default();
    let mut levels = selected.iter().filter_map(|object| ContentZoom::level(object));
    let Some(level) = levels.next() else { return rows };
    let level = levels.all(|other| other == level).then_some(level);
    rows.add("Zoom In", Does::Run(Action::ZoomContentIn));
    rows.add("Zoom Out", Does::Run(Action::ZoomContentOut));
    rows.rule();
    for preset in [500, 750, 1000, 1250, 1500, 2000] {
        let item = rows.add(format!("{}%", preset / 10), Does::Zoom(preset));
        item.mark = (level == Some(preset)).then_some(Mark::Check);
    }
    rows
}

fn styles(rows: &mut Rows, selected: &[&BoardObject]) {
    /// What all have, if they have the same.
    fn common<T: PartialEq>(mut all: impl Iterator<Item = T>) -> Option<Option<T>> {
        let first = all.next()?;
        Some(all.all(|other| other == first).then_some(first))
    }
    let colors = selected.iter().filter_map(|object| {
        let (shape, arrow) = drawn_as(object);
        shape.map(|shape| shape.color).or_else(|| arrow.map(|arrow| arrow.color))
    });
    if let Some(now) = common(colors) {
        let mut colors = Rows::default();
        for (color, label) in SWATCHES {
            let item = colors.add(label, Does::Style(DrawingChange::Color(color)));
            item.mark = Some(Mark::Color(color, now == Some(color)));
        }
        rows.more("Color", colors);
    }
    let fills = selected.iter().filter_map(|object| {
        object.shape().filter(|shape| matches!(shape.kind, ShapeKind::Rect | ShapeKind::Ellipse)).map(|shape| shape.fill)
    });
    if let Some(now) = common(fills) {
        let mut fills = Rows::default();
        for (fill, label) in [(Fill::None, "None"), (Fill::Semi, "Tint"), (Fill::Solid, "Solid")] {
            fills.add(label, Does::Style(DrawingChange::Fill(fill))).mark = Some(Mark::Fill(fill, now == Some(fill)));
        }
        rows.more("Fill", fills);
    }
}

pub(super) struct ContextMenu {
    rows: Rows,
    at: Point<Pixels>,
    /// `at` on the board, where a new tile goes.
    world: [f64; 2],
    file: Option<EditTarget>,
    cursor: Option<usize>,
    /// The item whose submenu shows, and the cursor in that.
    open: Option<(usize, Option<usize>)>,
    pointer: Point<Pixels>,
    /// The right button that opened it is still down and has moved.
    dragged: bool,
    crossing: Option<Task<()>>,
    typed: (String, Instant),
}

/// Where the menu and its submenu are in a window of `space`: beside the pointer, or on its other
/// side where there is no room.
fn place(rows: &Rows, at: Point<Pixels>, open: Option<usize>, space: Size<Pixels>, chrome: ChromeTextSize) -> [Option<Bounds<Pixels>>; 2] {
    let fit = |rows: &Rows, x: [Pixels; 2], y: [Pixels; 2]| {
        let mut menu = rows.size(chrome);
        menu.height = menu.height.min(space.height - MARGIN * 2.);
        let far = point(space.width - MARGIN - menu.width, space.height - MARGIN - menu.height);
        let x = if x[0] <= far.x { x[0] } else { x[1] - menu.width };
        let y = if y[0] <= far.y || y[1] - menu.height < MARGIN { y[0] } else { y[1] - menu.height };
        Bounds::new(point(x.min(far.x).max(MARGIN), y.min(far.y).max(MARGIN)), menu)
    };
    let main = fit(rows, [at.x + px(1.), at.x - px(1.)], [at.y + px(1.), at.y - px(1.)]);
    let sub = open.and_then(|row| Some((row, rows.submenu(row)?))).map(|(row, sub)| {
        let top = main.top() + rows.top(row, chrome) + rows.scroll.offset().y;
        // The last resort for its height is its own top, as a submenu never flips above its item.
        fit(sub, [main.right() - px(3.), main.left() + px(3.)], [top, px(0.)])
    });
    [Some(main), sub]
}

impl Viewer {
    /// A right press that no program or page took: it selects what is under it and opens its menu.
    pub(super) fn context_press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let at = xy(event.position);
        if self.space_down || self.drag.is_some() {
            return;
        }
        let Some(scene) = self.scene.as_ref() else { return };
        let members = self.active_group(scene).map(BoardObject::members);
        let shapes = CanvasHit::Select { shapes: true };
        let hit = self.arrow_at(scene, at).or_else(|| Self::object_at(scene, self.camera, shapes, None, at, members))
            .map(|object| object.id.clone());
        if !matches!(self.tool, Tool::Select | Tool::Move) {
            self.set_tool(Tool::Select);
        }
        let inside = hit.as_deref().is_some_and(|id| {
            self.terminals.typing() == Some(id) || self.browsers.typing(Some(id))
        });
        if !inside {
            // Copy Text needs the text that is selected in the tile.
            let input = hit.as_deref().filter(|id| self.code_selected_text(id).is_some())
                .map(|_| std::mem::take(&mut self.code_input));
            self.leave_tile(window, cx);
            self.code_input = input.unwrap_or_default();
        }
        match &hit {
            Some(id) if !self.selection.contains(id) => {
                self.selection.select(id);
                self.acknowledge_selection(false, cx);
            }
            _ => {}
        }
        self.open_context_menu(event.position, hit.is_none(), Some(at), window, cx);
        cx.notify();
    }

    /// Whether `key` asks for the menu. Shift+F10 is a terminal program's or a page's own key.
    pub(super) fn context_menu_key(&self, key: &Keystroke, window: &Window) -> bool {
        if !self.keyboard.is_focused(window) || key.modifiers.control || key.modifiers.alt || key.modifiers.platform {
            return false;
        }
        key.key == "menu" || key.key == "f10" && key.modifiers.shift && self.terminals.typing().is_none()
            && self.browser_typing(window).is_none() && !self.navigation_takes_text()
    }

    pub(super) fn context_menu_from_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drawer || self.drag.is_some() || self.navigation_takes_text() {
            return;
        }
        let Some(scene) = self.scene.as_ref() else { return };
        let viewport = self.viewport(window);
        let frame = scene.objects.iter().find(|object| self.selection.contains(&object.id))
            .map(|object| self.camera.screen_frame(object.frame));
        let [x, y] = frame.map_or_else(|| center(viewport), |frame| [
            (frame.x + 24.).clamp(viewport.x, viewport.x + viewport.w),
            (frame.y + TILE_HEADER * self.camera.zoom()).clamp(viewport.y, viewport.y + viewport.h),
        ]);
        self.open_context_menu(point(pixels(x), pixels(y)), frame.is_none(), None, window, cx);
        if let Some(menu) = &mut self.context_menu {
            menu.cursor = menu.rows.step(None, true);
        }
        cx.notify();
    }

    fn open_context_menu(&mut self, at: Point<Pixels>, board: bool, aim: Option<[f64; 2]>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.scene.as_ref() else { return };
        let selected: Vec<_> = if board { Vec::new() } else { self.selection.objects(scene).collect() };
        let one = if let [object] = selected[..] { Some(object) } else { None };
        let file = one.and_then(|object| self.edit_target(object, aim, window));
        let facts = Facts {
            objects: scene.objects.iter().any(|object| object.drawable_frame().is_some()),
            live: matches!(self.availability, super::Availability::Live),
            editable: self.edit_scene().is_some_and(|scene| !scene.closed),
            inside: one.is_some_and(|object| {
                self.terminals.typing() == Some(&object.id) || self.browsers.typing(Some(&object.id))
            }),
            text: one.is_some_and(|object| self.selected_text(object).is_some()),
            file: file.is_some(),
            copies: !board && super::canvas_clipboard::copies(scene, &self.selection),
            groups: !board && GroupCommand::Group.action(&self.selection, scene).is_ok(),
            movable: self.arrange_count(),
            pictures: crate::offscreen::DRAWS,
            entered: self.entered_group.is_some(),
            attention: !scene.attention().is_empty(),
            default_branch: one.and_then(|object| self.changes.default_branch(&object.id)),
            selected,
        };
        let mut rows = menu(&facts);
        let terminal = one.is_some_and(|object| object.kind == Kind::Terminal);
        if rows.items.last().is_some_and(Option::is_none) {
            rows.items.pop();
        }
        if rows.items.is_empty() {
            return;
        }
        self.show_menu(rows, at, file, terminal, window, cx);
    }

    /// The board's zooms, over the footer's number at `at`.
    pub(super) fn open_zoom_menu(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.zoom_clamp.is_some() || self.open_menu.is_some() || self.dialogs().into_iter().any(|open| open) {
            return;
        }
        let mut rows = Rows::default();
        for percent in [50, 75, 100, 200].into_iter().take(if self.expanded_zoom() { 4 } else { 3 }) {
            let shown = (self.camera.zoom() * 100. - f64::from(percent)).abs() < 0.5;
            rows.add(format!("{percent}%"), Does::Board(percent)).mark = shown.then_some(Mark::Check);
        }
        rows.rule();
        rows.run(Action::ZoomFit);
        self.show_menu(rows, at, None, false, window, cx);
        cx.notify();
    }

    fn show_menu(
        &mut self, mut rows: Rows, at: Point<Pixels>, file: Option<EditTarget>, terminal: bool, window: &mut Window, cx: &mut Context<Self>,
    ) {
        self.measure(&mut rows, terminal, window);
        self.keyboard.focus(window, cx);
        self.here.take();
        self.context_menu = Some(ContextMenu {
            rows, at, world: self.camera.world(xy(at)), file, cursor: None, open: None, pointer: at,
            dragged: false, crossing: None, typed: (String::new(), Instant::now()),
        });
    }

    fn selected_text(&self, object: &BoardObject) -> Option<String> {
        match object.kind {
            Kind::Terminal => self.terminal_selected_text(&object.id),
            Kind::Code => self.code_selected_text(&object.id),
            Kind::Changes => self.changes_selected_text(&object.id),
            _ => None,
        }
    }

    /// Fills in the keys, and the width that the widest item needs.
    fn measure(&self, rows: &mut Rows, terminal: bool, window: &Window) {
        let chrome = self.chrome_text();
        let width = |label: &SharedString| {
            let run = TextRun {
                len: label.len(), font: gpui::font(settings::ui_font()), color: gpui::black(),
                background_color: None, underline: None, strikethrough: None,
            };
            window.text_system().layout_line(label, chrome.px(13.), &[run], None).width.ceil()
        };
        let marks = rows.items.iter().flatten().any(|item| item.mark.is_some());
        let mut widest = chrome.px(176.);
        for item in rows.items.iter_mut().flatten() {
            match &mut item.does {
                Ok(does) => item.key = self.item_key(does, terminal),
                Err(rows) => self.measure(rows, terminal, window),
            }
            let after = match (&item.key, &item.does) {
                (Some(key), _) => chrome.px(32.) + width(key),
                (None, Err(_)) => chrome.px(26.),
                _ => px(0.),
            };
            widest = widest.max(width(&item.label) + after + if marks { chrome.px(24.) } else { px(0.) });
        }
        rows.width = widest + PAD * 2. + px(16.);
    }

    fn item_key(&self, does: &Does, terminal: bool) -> Option<SharedString> {
        let action = match does {
            Does::Run(Action::Inspect) if self.shortcuts.is_default(Action::Inspect) => return Some("I".into()),
            Does::Run(action) | Does::Here(action) => *action,
            Does::Zoom(1000) => Action::ResetContentZoom,
            Does::Board(100) => Action::ActualSize,
            Does::Board(50) => return Some("3".into()),
            Does::EditFile => Action::EditHere,
            Does::EditText => return Some("E".into()),
            Does::CopyText | Does::PasteText if terminal => {
                let name = if *does == Does::CopyText { "C" } else { "V" };
                return Some(format!("{}{name}", if cfg!(target_os = "macos") { "⌘" } else { "Ctrl+Shift+" }).into());
            }
            Does::CopyText => Action::Copy,
            Does::Zoom(_) | Does::Board(_) | Does::Style(_) | Does::PasteText | Does::OpenPage | Does::Compare(_) => return None,
        };
        self.shortcuts.display(action).map(Into::into)
    }

    pub(super) fn context_key(&mut self, key: &Keystroke, held: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.context_menu else { return };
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
        let inner = menu.open.and_then(|(row, cursor)| Some((row, cursor?)));
        let rows = inner.and_then(|(row, _)| menu.rows.submenu(row)).unwrap_or(&menu.rows);
        let cursor = inner.map(|(_, cursor)| cursor).or(menu.cursor);
        let to = match key.key.as_str() {
            "escape" | "left" if inner.is_some() => {
                menu.open = None;
                return;
            }
            "escape" | "menu" if !held => {
                self.context_menu = None;
                return;
            }
            "down" => rows.step(cursor, true),
            "up" => rows.step(cursor, false),
            "home" => rows.step(None, true),
            "end" => rows.step(None, false),
            name @ ("enter" | "space" | "right") if !spaced => {
                let Some(cursor) = cursor else { return };
                if let Some(sub) = rows.submenu(cursor) {
                    menu.open = Some((cursor, sub.step(None, true)));
                } else if name != "right" && !held {
                    self.choose(inner.is_some(), cursor, window, cx);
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
                rows.typed(cursor, &menu.typed.0)
            }
        };
        let Some(to) = to else { return };
        rows.scroll.scroll_to_item(to);
        match inner {
            Some((row, _)) => menu.open = Some((row, Some(to))),
            None => (menu.cursor, menu.open) = (Some(to), None),
        }
    }

    /// The pointer moved over an item. On its way into an open submenu it may cross others.
    fn hover_item(&mut self, inner: bool, row: usize, at: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let chrome = self.chrome_text();
        let Some(menu) = &mut self.context_menu else { return };
        let moved = at - std::mem::replace(&mut menu.pointer, at);
        let from = at - menu.at;
        menu.dragged |= f32::from(from.x).hypot(f32::from(from.y)) > DRAGGED;
        if inner {
            menu.crossing = None;
            if let Some((_, cursor)) = &mut menu.open && *cursor != Some(row) {
                *cursor = Some(row);
                cx.notify();
            }
            return;
        }
        let open = menu.open.map(|(open, _)| open);
        if open.is_some_and(|open| open != row) {
            let [main, sub] = place(&menu.rows, menu.at, open, window.viewport_size(), chrome);
            let right = main.zip(sub).is_some_and(|(main, sub)| sub.left() > main.left());
            let toward = if right { moved.x } else { -moved.x };
            if toward > px(0.) && moved.y.abs() < toward * 3. {
                if menu.crossing.is_none() {
                    menu.crossing = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(CROSSING).await;
                        let _ = this.update(cx, |viewer, cx| viewer.point_at(row, cx));
                    }));
                }
                return;
            }
        }
        self.point_at(row, cx);
    }

    fn point_at(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.context_menu else { return };
        menu.crossing = None;
        let open = menu.rows.submenu(row).map(|_| (row, None));
        if menu.cursor != Some(row) || menu.open.map(|(open, _)| open) != open.map(|(open, _)| open) {
            (menu.cursor, menu.open) = (Some(row), open);
            cx.notify();
        }
    }

    fn choose(&mut self, inner: bool, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = &self.context_menu else { return };
        let rows = if inner { menu.open.and_then(|(open, _)| menu.rows.submenu(open)) } else { Some(&menu.rows) };
        let Some(Ok(does)) = rows.and_then(|rows| rows.item(row)).map(|item| &item.does) else { return };
        let does = does.clone();
        let menu = self.context_menu.take().unwrap();
        cx.notify();
        let object = self.scene.as_ref().zip(self.selection.single()).and_then(|(scene, id)| scene.object(id));
        match does {
            Does::Run(action) => self.dispatch_action(action, Asked::Context, window, cx),
            Does::Here(action) => {
                self.here.set(Some(menu.world));
                self.dispatch_action(action, Asked::Context, window, cx);
            }
            Does::Zoom(level) => self.zoom_content(ContentZoom::To(level)),
            Does::Board(percent) => self.zoom_level(f64::from(percent) / 100., self.viewport(window)),
            Does::Style(change) => self.choose_drawing_style(change, window, cx),
            Does::EditText => self.edit_selected(window, cx),
            Does::EditFile => {
                if let Some(file) = menu.file {
                    self.edit_here(file, window, cx);
                }
            }
            Does::CopyText => {
                if let Some(text) = object.and_then(|object| self.selected_text(object)) {
                    crate::clipboard::write(cx, text).detach();
                }
            }
            Does::PasteText => self.paste_terminal_clipboard(cx),
            Does::OpenPage => {
                if let Some(url) = object.and_then(BoardObject::full_text).filter(|url| web(url)) {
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
        }
    }

    /// The menu of what the changes tile `id`, which is selected, can be compared with, at `at`.
    pub(super) fn open_compare_menu(&mut self, id: &str, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(object) = self.edit_scene().and_then(|scene| scene.object(id)) else { return };
        let mut rows = compared(object, self.changes.default_branch(id));
        self.measure(&mut rows, false, window);
        self.context_menu = Some(ContextMenu {
            rows, at, world: self.camera.world(xy(at)), file: None, cursor: None, open: None, pointer: at,
            dragged: false, crossing: None, typed: (String::new(), Instant::now()),
        });
        cx.notify();
    }

    pub(super) fn context_menu_layer(&self, window: &Window, cx: &Context<Self>) -> Option<Div> {
        let menu = self.context_menu.as_ref()?;
        let chrome = self.chrome_text();
        let open = menu.open.map(|(row, _)| row);
        let [main, sub] = place(&menu.rows, menu.at, open, window.viewport_size(), chrome);
        let sub = sub.zip(open.and_then(|row| menu.rows.submenu(row)))
            .map(|(bounds, rows)| panel(rows, menu.open.and_then(|(_, cursor)| cursor), bounds, true, chrome, cx));
        let close = |viewer: &mut Self, cx: &mut Context<Self>| {
            viewer.context_menu = None;
            cx.notify();
        };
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
                if let Some(menu) = &mut viewer.context_menu {
                    menu.dragged = false;
                }
            }))
            .children(main.map(|bounds| panel(&menu.rows, menu.cursor, bounds, false, chrome, cx)))
            .children(sub))
    }
}

fn panel(rows: &Rows, cursor: Option<usize>, bounds: Bounds<Pixels>, inner: bool, chrome: ChromeTextSize, cx: &Context<Viewer>) -> AnyElement {
    let marks = rows.items.iter().flatten().any(|item| item.mark.is_some());
    let list = div().id(("context-menu", usize::from(inner))).size_full().overflow_y_scroll().track_scroll(&rows.scroll)
        .p(PAD - px(1.)).text_size(chrome.px(13.))
        .children(rows.items.iter().enumerate().map(|(row, item)| {
            let Some(item) = item else {
                return div().flex_none().h(RULE).px_1().flex().items_center()
                    .child(div().w_full().h(px(1.)).bg(rgb(HAIRLINE)));
            };
            div().flex_none().h(row_height(chrome)).px(px(8.)).flex().items_center().rounded(control())
                .when(cursor == Some(row), |line| line.bg(rgb(HIGHLIGHT)))
                .when(marks, |line| line.child(div().flex_none().w(chrome.px(24.)).h(chrome.px(16.))
                    .children(item.mark.map(|mark| marked(mark, chrome.px(16.))))))
                .child(div().flex_1().min_w_0().truncate().child(item.label.clone()))
                .children(item.key.clone().map(|key| div().flex_none().text_size(chrome.px(12.)).text_color(rgb(MUTED)).child(key)))
                .when(item.does.is_err(), |line| line.child(icons::RIGHT.draw(chrome.px(16.), MUTED)))
                .on_mouse_move(cx.listener(move |viewer, event: &MouseMoveEvent, window, cx| {
                    viewer.hover_item(inner, row, event.position, window, cx);
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(move |viewer, _: &MouseUpEvent, window, cx| {
                    viewer.choose(inner, row, window, cx);
                }))
                .on_mouse_up(MouseButton::Right, cx.listener(move |viewer, _: &MouseUpEvent, window, cx| {
                    if viewer.context_menu.as_ref().is_some_and(|menu| menu.dragged) {
                        viewer.choose(inner, row, window, cx);
                    }
                }))
        }));
    floating(div()).absolute().left(bounds.left()).top(bounds.top()).w(bounds.size.width).h(bounds.size.height)
        .occlude()
        .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_: &MouseDownEvent, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Middle, |_: &MouseDownEvent, _, cx| cx.stop_propagation())
        .child(list)
        .into_any_element()
}

fn marked(mark: Mark, side: Pixels) -> AnyElement {
    match mark {
        Mark::Check => icons::CHECK.draw(side, INK).into_any_element(),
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
    use serde_json::{Value, json};

    fn object(kind: &str, props: Value) -> BoardObject {
        serde_json::from_str(&json!({
            "id": format!("obj_{kind}"), "type": kind, "z": 1, "rev": 1,
            "frame": {"x": 0, "y": 0, "w": 400, "h": 300}, "props": props,
        }).to_string()).unwrap()
    }

    fn labels(rows: &Rows) -> Vec<&str> {
        rows.items.iter().flatten().map(|item| item.label.as_ref()).collect()
    }

    /// The items for `selected` on a board that can be edited, as `menu` is asked.
    fn shown<'a>(selected: &'a [BoardObject], also: impl FnOnce(&mut Facts<'a>)) -> Rows {
        let mut facts = Facts { selected: selected.iter().collect(), objects: true, live: true, editable: true, ..Facts::default() };
        also(&mut facts);
        menu(&facts)
    }

    fn has(rows: &Rows, label: &str) -> bool {
        labels(rows).contains(&label)
    }

    #[test]
    fn the_menu_of_the_empty_board_creates_and_pastes_only_where_it_can() {
        let rows = shown(&[], |_| {});
        for label in ["New Terminal Here", "New Note Here", "New Browser Tile Here…", "New HTML Tile Here", "Paste", "Open File…", "Select All", "Zoom to Fit"] {
            assert!(has(&rows, label), "{label}");
        }
        assert!(!has(&rows, "Exit Group"));
        assert_eq!(labels(&shown(&[], |facts| facts.editable = false)), ["Select All", "Zoom to Fit"]);
        assert!(shown(&[], |facts| (facts.editable, facts.objects) = (false, false)).items.is_empty());
    }

    #[test]
    fn a_tile_has_the_items_of_its_kind() {
        let code = [object("code", json!({"path": "a.rs"}))];
        let rows = shown(&code, |facts| (facts.file, facts.copies) = (true, true));
        for label in ["Edit Here", "Go to Definition", "Copy", "Duplicate", "Content Zoom", "Copy Object ID", "Delete"] {
            assert!(has(&rows, label), "{label}");
        }
        for label in ["Copy Text", "Align", "Color", "Fill", "Group", "Leave Tile"] {
            assert!(!has(&rows, label), "{label}");
        }
        assert!(has(&shown(&code, |facts| facts.text = true), "Copy Text"));

        let terminal = [object("terminal", json!({}))];
        let rows = shown(&terminal, |facts| facts.inside = true);
        assert!(has(&rows, "Paste") && has(&rows, "Leave Tile") && has(&rows, "Delete") && !has(&rows, "Duplicate"));
        let follow = rows.items.iter().flatten().find(|item| item.label == "Follow Files").unwrap();
        assert_eq!(follow.mark, Some(Mark::Check));

        let note = [object("note", json!({"markdown": "text"}))];
        let rows = shown(&note, |facts| facts.pictures = true);
        for label in ["Edit", "Copy as Markdown", "Save as Markdown…", "Copy as Image", "Save as PNG…"] {
            assert!(has(&rows, label), "{label}");
        }
        let group = [object("group", json!({"title": "g", "members": ["obj_note"]}))];
        let rows = shown(&group, |_| {});
        assert!(has(&rows, "Enter Group") && has(&rows, "Rename") && has(&rows, "Ungroup") && !has(&rows, "Content Zoom"));

        let compared = |props: Value| {
            let changes = [object("changes", props)];
            let rows = shown(&changes, |facts| facts.default_branch = Some("main"));
            let row = rows.items.iter().position(|item| item.as_ref().is_some_and(|item| item.label == "Compare With")).unwrap();
            rows.submenu(row).unwrap().items.iter().flatten()
                .map(|item| format!("{}{}", if item.mark.is_some() { "✓ " } else { "" }, item.label)).collect::<Vec<_>>()
        };
        assert_eq!(compared(json!({})), ["✓ Uncommitted Changes", "Branch vs main", "Commit or Ref…"]);
        assert_eq!(compared(json!({"base": "v1", "head": "v2"})), ["Branch vs main", "✓ vs v1", "Commit or Ref…"]);

        let page = [object("browser", json!({"url": "file:///etc/passwd"}))];
        assert!(!has(&shown(&page, |_| {}), "Open in Browser"));
    }

    #[test]
    fn a_drawing_offers_the_styles_it_has_and_marks_the_one_it_uses() {
        let rect = object("shape", json!({"kind": "rect", "color": "blue", "fill": "solid"}));
        let arrow = object("arrow", json!({"from": {"x": 0, "y": 0}, "to": {"x": 9, "y": 9}, "color": "red"}));
        let marks = |rows: &Rows, menu: &str| -> Vec<Option<Mark>> {
            let at = rows.items.iter().position(|item| item.as_ref().is_some_and(|item| item.label == menu));
            at.and_then(|at| rows.submenu(at)).into_iter()
                .flat_map(|sub| sub.items.iter().flatten().map(|item| item.mark)).collect()
        };
        let one = [rect];
        let rows = shown(&one, |_| {});
        assert!(has(&rows, "Edit Text"));
        assert!(marks(&rows, "Color").contains(&Some(Mark::Color(DrawingColor::Blue, true))));
        assert_eq!(marks(&rows, "Fill").last(), Some(&Some(Mark::Fill(Fill::Solid, true))));
        let [rect] = one;
        let both = [rect, arrow];
        let rows = shown(&both, |_| {});
        // Two colors: neither is the selection's.
        assert!(marks(&rows, "Color").iter().all(|mark| matches!(mark, Some(Mark::Color(_, false)))));
        assert!(!has(&shown(&both[1..], |_| {}), "Fill"));
    }

    #[test]
    fn several_objects_align_group_and_are_deleted_with_their_terminals() {
        let tiles = [object("note", json!({"markdown": "a"})), object("terminal", json!({})), object("code", json!({"path": "b"}))];
        let rows = shown(&tiles, |facts| (facts.movable, facts.groups) = (3, true));
        assert!(has(&rows, "Group") && has(&rows, "Delete 3 Objects") && has(&rows, "Copy Object IDs"));
        assert!(!has(&rows, "Edit") && !has(&rows, "Follow Files"));
        let align = rows.items.iter().position(|item| item.as_ref().is_some_and(|item| item.label == "Align")).unwrap();
        assert_eq!(rows.submenu(align).unwrap().items.iter().flatten().count(), 8);
        let locked = shown(&tiles, |facts| facts.editable = false);
        for label in ["Bring to Front", "Align", "Content Zoom", "Group", "Delete 3 Objects", "Duplicate"] {
            assert!(!has(&locked, label), "{label}");
        }
    }

    #[test]
    fn keys_skip_rules_go_round_and_find_items_by_what_is_typed() {
        let rows = shown(&[], |_| {});
        let at = |label: &str| rows.items.iter().position(|item| item.as_ref().is_some_and(|item| item.label == label)).unwrap();
        assert_eq!(rows.step(None, true), Some(0));
        assert_eq!(rows.step(Some(0), false), Some(at("Zoom to Fit")));
        assert_eq!(rows.step(Some(at("Zoom to Fit")), true), Some(0));
        assert_eq!(rows.step(Some(at("New HTML Tile Here")), true), Some(at("Paste")));
        assert_eq!(rows.typed(None, "p"), Some(at("Paste")));
        // Again: the next with that letter. More letters: the same item while it still fits.
        assert_eq!(rows.typed(Some(0), "n"), Some(1));
        assert_eq!(rows.typed(Some(0), "new h"), Some(at("New HTML Tile Here")));
        assert_eq!(rows.typed(Some(0), "x"), None);
    }

    #[test]
    fn a_menu_and_its_submenu_stay_in_the_window() {
        let chrome = ChromeTextSize::default();
        let space = size(px(800.), px(500.));
        let mut rows = Rows { width: px(220.), ..Rows::default() };
        for _ in 0..12 {
            rows.run(Action::Copy);
        }
        let mut sub = Rows { width: px(180.), ..Rows::default() };
        for _ in 0..8 {
            sub.run(Action::Copy);
        }
        rows.more("Align", sub);
        for (x, y) in [(10., 10.), (790., 490.), (400., 250.), (500., 0.), (0., 499.)] {
            for bounds in place(&rows, point(px(x), px(y)), Some(12), space, chrome).into_iter().flatten() {
                assert!(bounds.left() >= px(0.) && bounds.top() >= px(0.), "{x} {y}");
                assert!(bounds.right() <= space.width && bounds.bottom() <= space.height, "{x} {y}");
            }
            let [main, sub] = place(&rows, point(px(x), px(y)), Some(12), space, chrome).map(Option::unwrap);
            // The submenu never covers the menu's items.
            assert!(sub.left() >= main.right() - px(4.) || sub.right() <= main.left() + px(4.), "{x} {y}");
        }
        // In a window that is too low the menu scrolls.
        let low = size(px(800.), px(120.));
        assert_eq!(place(&rows, point(px(5.), px(5.)), None, low, chrome)[0].unwrap().size.height, px(112.));
    }
}
