//! What the right button and the Menu key offer: on the empty board, one tile, several, a group or a
//! drawing. An item that cannot apply is left out, and every item runs a command that a key or another
//! menu also runs.

use super::app_menu::{Asked, icon};
use super::canvas_edit::{ContentZoom, GroupCommand};
use super::drawing_toolbar::SWATCHES;
use super::icons;
use super::menu::{Anchor, Does, Mark, Menu, Rows};
use super::shortcuts_config::Action;
use super::{BODY_ZOOM, CanvasHit, TILE_HEADER, Tool, Viewer, center, pixels, xy};
use super::browser_verbs::is_served_here;
use super::draws_on::{self, Machine};
use easl_desktop::{Arrow, BoardObject, DrawingChange, Fill, Kind, Opens, ReviewChange, Shape, ShapeKind};
use gpui::{Context, Keystroke, MouseDownEvent, Pixels, Point, Window, point};
use std::collections::BTreeSet;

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
    /// It is a terminal that can take the clipboard.
    pastes: bool,
    /// Edit Here has a file and a line.
    file: bool,
    /// What Mention adds to the prompt.
    mention: Option<&'a super::point_at::Asked>,
    /// A node of a call graph is picked, and what is behind it can be shown or hidden.
    node: bool,
    opens: Option<(Opens, bool)>,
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
    /// The profiles of the board's browser tiles.
    profiles: BTreeSet<&'a str>,
    /// The machines that can draw its page, by their labels, and whether each does now.
    machines: Vec<(String, Machine, bool)>,
    /// The board's files are on this machine.
    here: bool,
}

fn drawn_as(object: &BoardObject) -> (Option<&Shape>, Option<&Arrow>) {
    (object.shape(), object.arrow())
}

fn menu(facts: &Facts<'_>) -> Rows {
    let mut rows = all(facts);
    for item in rows.items_mut() {
        if let (None, Ok(Does::Run(action) | Does::Here(action))) = (&item.mark, &item.does) {
            item.mark = icon(*action).map(Mark::Icon);
        }
    }
    rows
}

fn all(facts: &Facts<'_>) -> Rows {
    use Action::*;
    let mut rows = Rows::default();
    let editable = facts.editable;
    if facts.selected.is_empty() {
        if editable {
            for (label, action) in [
                ("New Terminal Here", NewTerminal), ("New Note Here", NewNote), ("New Browser Tile Here…", NewBrowser),
                ("New HTML Tile Here", NewHtml), ("Open File…", OpenFileAsCode),
            ] {
                rows.add(label, Does::Here(action));
            }
            rows.run(ReviewChanges);
            rows.rule();
            rows.add(Paste.label(), Does::Here(Paste));
        }
        if facts.objects {
            rows.run(SelectAll);
            rows.rule();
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
    let note = matches!(facts.selected[..], [object] if object.kind == Kind::Note) && facts.live;
    let pictures = facts.pictures && facts.selected.iter().any(|object| object.drawable_frame().is_some());
    if facts.copies && facts.live {
        rows.run(Copy);
    }
    if note {
        rows.add("Copy as Markdown", Does::Run(CopyNoteMarkdown));
    }
    if pictures {
        rows.run(CopyAsImage);
    }
    if facts.copies && facts.live && editable {
        rows.add("Duplicate", Does::Run(Duplicate));
    }
    if let Some(mention) = &facts.mention {
        rows.add(mention.noun().map_or_else(|| MentionCurrent.label().into(), |noun| format!("Mention {noun}")), Does::Mention)
            .icon(icons::AT);
    }
    rows.rule();
    if editable {
        let mut arrange = Rows::default();
        for action in [Some(BringToFront), Some(SendToBack), facts.groups.then_some(Group)].into_iter().flatten() {
            arrange.run(action).mark = icon(action).map(Mark::Icon);
        }
        if facts.movable >= 2 {
            arrange.rule();
            align(&mut arrange, facts.movable);
        }
        rows.more("Arrange", arrange).icon(icons::LAYERS);
        let zooms = zooms(&facts.selected);
        if zooms.items().next().is_some() {
            rows.more("Content Zoom", zooms).icon(icons::ZOOM);
        }
        styles(&mut rows, &facts.selected);
        rows.rule();
    }
    if note {
        rows.add("Save as Markdown…", Does::Run(SaveNoteMarkdown));
    }
    if pictures {
        rows.run(SaveAsPng);
    }
    rows.run(Inspect);
    rows.add(if facts.selected.len() == 1 { "Copy Object ID" } else { "Copy Object IDs" }, Does::Run(CopyObjectIDs));
    if editable {
        rows.rule();
        let label = match facts.selected.len() {
            1 => "Delete".into(),
            count => format!("Delete {count} Objects"),
        };
        rows.add(label, Does::Run(Delete)).ends = true;
    }
    rows
}

/// What only this kind of object has.
fn single(rows: &mut Rows, facts: &Facts<'_>, object: &BoardObject) {
    use Action::*;
    let Facts { editable, live, .. } = *facts;
    if facts.file && editable {
        rows.add(EditHere.label(), Does::EditFile).icon(icons::DRAW);
    }
    if facts.text {
        rows.add(if object.kind == Kind::Terminal { "Copy" } else { "Copy Text" }, Does::CopyText).icon(icons::COPY);
    }
    match object.kind {
        Kind::Code if editable => {
            rows.rule();
            for action in [GoToDefinition, OpenDefinitionInNewTile, FindReferences, ShowOutline] {
                rows.run(action);
            }
        }
        Kind::Terminal => {
            if facts.pastes {
                rows.add("Paste", Does::PasteText).icon(icons::PASTE);
            }
            if editable {
                rows.rule();
                rows.run(FollowFiles).check(object.terminal_follows);
            }
        }
        Kind::Note if editable => drop(rows.add("Edit", Does::EditText).icon(icons::DRAW)),
        Kind::Browser => {
            if live {
                rows.run(ReloadPage);
                rows.add("Edit Address", Does::Run(Address));
            }
            if object.full_text().is_some_and(web) {
                rows.add("Open in Browser", Does::OpenPage).icon(icons::EXTERNAL);
            }
            if editable && let Some(page) = object.page.as_deref() {
                rows.rule();
                let name = page.profile.as_deref().map_or_else(|| "Profile".into(), |name| format!("Profile ({name})"));
                rows.more(name, profiles(facts, object, page.profile.as_deref()));
                if facts.machines.iter().any(|(.., drawn)| !drawn) {
                    rows.more("Draws On", draws_on::rows(&object.id, facts.machines.clone()));
                }
                if page.reloads || facts.here && (page.url.starts_with("file:") || is_served_here(&page.url)) {
                    let (id, on) = (object.id.clone(), !page.reloads);
                    rows.call("Reload When Files Change", move |viewer, _, cx| viewer.set_page(&id, ReviewChange::Reload(on), cx))
                        .check(page.reloads);
                }
            }
        }
        Kind::Group => {
            rows.run(EnterGroup);
            if editable {
                rows.add("Rename", Does::EditText).icon(icons::DRAW);
                rows.run(Ungroup);
            }
        }
        Kind::Diagram if editable && object.calls().is_some() => {
            if facts.node {
                rows.call("Open Code", |viewer, window, cx| _ = viewer.open_node(window, cx)).icon(icons::CODE);
            }
            if let Some((opens, callers)) = facts.opens {
                let (label, icon) = match (opens, callers) {
                    (Opens::More, true) => ("Show Callers", icons::PLUS),
                    (Opens::More, false) => ("Show Calls", icons::PLUS),
                    (Opens::Less, true) => ("Hide Callers", icons::MINUS),
                    (Opens::Less, false) => ("Hide Calls", icons::MINUS),
                };
                rows.call(label, |viewer, _, cx| viewer.turn_node(cx)).icon(icon);
            }
            if live {
                let id = object.id.clone();
                rows.call("Refresh", move |viewer, _, cx| {
                    viewer.graphs.calls.again(&id);
                    cx.notify();
                }).icon(icons::RESTART);
            }
        }
        Kind::Changes if editable => {
            let compared = compared(object, facts.default_branch);
            if compared.items().next().is_some() {
                rows.more("Compare With", compared).icon(icons::CHANGES);
            }
        }
        Kind::Shape if editable && super::note_editor::holds_text(object) => {
            rows.add("Edit Text", Does::EditText).icon(icons::DRAW);
        }
        Kind::Arrow if editable => drop(rows.add("Edit Label", Does::EditText).icon(icons::DRAW)),
        _ => {}
    }
    if facts.inside {
        rows.rule();
        rows.run(LeaveTile);
    }
}

/// Whose cookies and logins the page of `object` can have, which has those of `now`.
fn profiles(facts: &Facts<'_>, object: &BoardObject, now: Option<&str>) -> Rows {
    let mut rows = Rows::default();
    for name in std::iter::once(None).chain(facts.profiles.iter().copied().map(Some)) {
        let (id, to) = (object.id.clone(), name.map(str::to_owned));
        rows.call(name.unwrap_or("Default").to_owned(), move |viewer, _, cx| {
            viewer.set_page(&id, ReviewChange::Profile(to.clone()), cx);
        }).check(name == now);
    }
    rows.rule();
    let id = object.id.clone();
    rows.call("New Profile…", move |viewer, window, cx| viewer.new_profile(id.clone(), window, cx));
    rows
}

/// What a changes tile can be compared with.
fn compared(object: &BoardObject, default_branch: Option<&str>) -> Rows {
    let mut rows = Rows::default();
    let Some(comparison) = object.comparison.as_deref() else { return rows };
    let base = if comparison.base.eq_ignore_ascii_case("head") { "HEAD" } else { comparison.base.as_str() };
    let mut add = |label: String, to: &str| {
        rows.add(label, Does::Compare(Some(to.to_owned()))).check(base == to);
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

pub(super) fn web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// Align, and Distribute for three objects or more.
pub(super) fn align(rows: &mut Rows, movable: usize) {
    use Action::*;
    let mut sections = [
        (2, &[AlignLeft, AlignCenter, AlignRight, AlignTop, AlignMiddle, AlignBottom][..]),
        (3, &[DistributeHorizontally, DistributeVertically]),
    ].into_iter().peekable();
    while let Some((least, actions)) = sections.next() {
        for &action in actions {
            rows.run(action).only(movable >= least).mark = Some(Mark::Line(action));
        }
        if sections.peek().is_some() {
            rows.rule();
        }
    }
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
        rows.add(format!("{}%", preset / 10), Does::Zoom(preset)).check(level == Some(preset));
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
            colors.add(label, Does::Style(DrawingChange::Color(color))).mark = Some(Mark::Color(color, now == Some(color)));
        }
        let shown = rows.more("Color", colors);
        shown.mark = Some(now.map_or(Mark::Icon(icons::PALETTE), |color| Mark::Color(color, false)));
    }
    let fills = selected.iter().filter_map(|object| {
        object.shape().filter(|shape| matches!(shape.kind, ShapeKind::Rect | ShapeKind::Ellipse)).map(|shape| shape.fill)
    });
    if let Some(now) = common(fills) {
        let mut fills = Rows::default();
        for (fill, label) in [(Fill::None, "None"), (Fill::Semi, "Tint"), (Fill::Solid, "Solid")] {
            fills.add(label, Does::Style(DrawingChange::Fill(fill))).mark = Some(Mark::Fill(fill, now == Some(fill)));
        }
        rows.more("Fill", fills).mark = Some(now.map_or(Mark::Icon(icons::FILL_SEMI), |fill| Mark::Fill(fill, false)));
    }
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
            let picked = hit.as_deref().filter(|id| self.question_selected_text(id).is_some())
                .and_then(|_| self.questions.picked.take());
            self.leave_tile(window, cx);
            (self.code_input, self.questions.picked) = (input.unwrap_or_default(), picked);
        }
        match &hit {
            Some(id) if !self.selection.contains(id) => {
                self.selection.select(id);
                self.acknowledge_selection(false, cx);
            }
            _ => {}
        }
        self.point_at_node(event.position, window);
        self.open_context_menu(event.position, hit.is_none(), Some(at), window, cx);
        cx.notify();
    }

    /// Whether `key` asks for the menu. Shift+F10 is a terminal program's or a page's own key.
    pub(super) fn context_menu_key(&self, key: &Keystroke, window: &Window) -> bool {
        if !self.keyboard.is_focused(window) || key.modifiers.control || key.modifiers.alt || key.modifiers.platform {
            return false;
        }
        key.key == "menu" && !self.browsers.typing(self.selection.single())
            || key.key == "f10" && key.modifiers.shift && self.board_has_keys(window)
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
        if let Some(menu) = &mut self.menu {
            menu.first();
        }
        cx.notify();
    }

    fn open_context_menu(&mut self, at: Point<Pixels>, board: bool, aim: Option<[f64; 2]>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.scene.as_ref() else { return };
        let selected: Vec<_> = if board { Vec::new() } else { self.selection.objects(scene).collect() };
        let one = if let [object] = selected[..] { Some(object) } else { None };
        let file = one.and_then(|object| self.edit_target(object, aim, window));
        let mention = one.zip(aim).and_then(|(object, at)| self.asked_at(object, at))
            .or_else(|| self.current_mention(scene, &selected));
        let facts = Facts {
            mention: mention.as_ref(),
            objects: scene.objects.iter().any(|object| object.drawable_frame().is_some()),
            live: matches!(self.availability, super::Availability::Live),
            editable: self.edit_scene().is_some_and(|scene| !scene.closed),
            inside: one.is_some_and(|object| {
                self.terminals.typing() == Some(&object.id) || self.browsers.typing(Some(&object.id))
            }),
            text: one.is_some_and(|object| self.selected_text(object).is_some()),
            pastes: one.is_some_and(|object| self.camera.zoom() >= BODY_ZOOM && self.terminals.takes_keys(&object.id)),
            file: file.is_some(),
            node: self.node_place().is_some(),
            opens: self.node_opens(),
            copies: !board && super::canvas_clipboard::copies(scene, &self.selection),
            groups: !board && GroupCommand::Group.action(&self.selection, scene).is_ok(),
            movable: self.arrange_count(),
            pictures: crate::offscreen::DRAWS,
            entered: self.entered_group.is_some(),
            attention: !scene.attention().is_empty(),
            default_branch: one.and_then(|object| self.changes.default_branch(&object.id)),
            profiles: scene.objects.iter().filter_map(|object| object.page.as_deref()?.profile.as_deref()).collect(),
            machines: one.map(|object| {
                draws_on::machines(object, self.browsers.own().as_ref(), self.browsers.attached(), self.connection.local())
            }).unwrap_or_default(),
            here: self.connection.local(),
            selected,
        };
        let mut menu = Menu::new(menu(&facts), Anchor::Pointer(at), Asked::Context);
        (menu.file, menu.mention) = (file, mention);
        self.show_menu(menu, window, cx);
    }

    pub(super) fn selected_text(&self, object: &BoardObject) -> Option<String> {
        match object.kind {
            Kind::Terminal => self.terminal_selected_text(&object.id),
            Kind::Code => self.code_selected_text(&object.id),
            Kind::Changes => self.changes_selected_text(&object.id),
            Kind::Question => self.question_selected_text(&object.id),
            _ => None,
        }
    }

    /// The menu of what the changes tile `id`, which is selected, can be compared with, at `at`.
    pub(super) fn open_compare_menu(&mut self, id: &str, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(object) = self.edit_scene().and_then(|scene| scene.object(id)) else { return };
        let rows = compared(object, self.changes.default_branch(id));
        self.show_menu(Menu::new(rows, Anchor::Pointer(at), Asked::Context), window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use easl_desktop::DrawingColor;
    use serde_json::{Value, json};

    fn object(kind: &str, props: Value) -> BoardObject {
        serde_json::from_str(&json!({
            "id": format!("obj_{kind}"), "type": kind, "z": 1, "rev": 1,
            "frame": {"x": 0, "y": 0, "w": 400, "h": 300}, "props": props,
        }).to_string()).unwrap()
    }

    fn labels(rows: &Rows) -> Vec<&str> {
        rows.items().map(|item| item.label.as_ref()).collect()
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

    fn sub<'a>(rows: &'a Rows, label: &str) -> Option<&'a Rows> {
        rows.items().find(|item| item.label == label)?.does.as_ref().err()
    }

    #[test]
    fn the_menu_of_the_empty_board_creates_and_pastes_only_where_it_can() {
        let rows = shown(&[], |_| {});
        for label in ["New Terminal Here", "New Note Here", "New Browser Tile Here…", "New HTML Tile Here", "Paste", "Open File…", "Select All", "Zoom to Fit"] {
            assert!(has(&rows, label), "{label}");
        }
        assert!(!has(&rows, "Exit Group"));
        assert_eq!(labels(&shown(&[], |facts| facts.editable = false)), ["Select All", "Zoom to Fit"]);
        assert!(shown(&[], |facts| (facts.editable, facts.objects) = (false, false)).lines.is_empty());
    }

    #[test]
    fn a_tile_has_the_items_of_its_kind() {
        let code = [object("code", json!({"path": "a.rs"}))];
        let rows = shown(&code, |facts| (facts.file, facts.copies) = (true, true));
        for label in ["Edit Here", "Go to Definition", "Open Definition in New Tile", "Copy", "Duplicate", "Content Zoom", "Arrange", "Copy Object ID", "Delete"] {
            assert!(has(&rows, label), "{label}");
        }
        for label in ["Copy Text", "Color", "Fill", "Leave Tile"] {
            assert!(!has(&rows, label), "{label}");
        }
        assert_eq!(labels(sub(&rows, "Arrange").unwrap()), ["Bring to Front", "Send to Back"]);
        assert!(has(&shown(&code, |facts| facts.text = true), "Copy Text"));

        let terminal = [object("terminal", json!({}))];
        let rows = shown(&terminal, |facts| (facts.inside, facts.pastes) = (true, true));
        assert!(has(&rows, "Paste") && has(&rows, "Leave Tile") && has(&rows, "Delete") && !has(&rows, "Duplicate"));
        let follow = rows.items().find(|item| item.label == "Follow Files").unwrap();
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
            sub(&rows, "Compare With").unwrap().items()
                .map(|item| format!("{}{}", if item.mark.is_some() { "✓ " } else { "" }, item.label)).collect::<Vec<_>>()
        };
        assert_eq!(compared(json!({})), ["✓ Uncommitted Changes", "Branch vs main", "Commit or Ref…"]);
        assert_eq!(compared(json!({"base": "v1", "head": "v2"})), ["Branch vs main", "✓ vs v1", "Commit or Ref…"]);

        let calls = [object("diagram", json!({"kind": "calls", "symbol": "pay"}))];
        assert!(!has(&shown(&calls, |_| {}), "Open Code") && has(&shown(&calls, |_| {}), "Refresh"));
        let node = |opens| shown(&calls, |facts| (facts.node, facts.opens) = (true, Some(opens)));
        assert!(has(&node((Opens::More, true)), "Open Code") && has(&node((Opens::More, true)), "Show Callers"));
        assert!(has(&node((Opens::Less, false)), "Hide Calls"));
        let graph = [object("diagram", json!({"kind": "graph", "knowledge": {"nodes": [{"id": "a", "label": "A"}]}}))];
        assert!(!has(&shown(&graph, |_| {}), "Refresh"));

        let page = [object("browser", json!({"url": "file:///etc/passwd"}))];
        assert!(!has(&shown(&page, |_| {}), "Open in Browser"));
    }

    #[test]
    fn a_drawing_offers_the_styles_it_has_and_marks_the_one_it_uses() {
        let rect = object("shape", json!({"kind": "rect", "color": "blue", "fill": "solid"}));
        let arrow = object("arrow", json!({"from": {"x": 0, "y": 0}, "to": {"x": 9, "y": 9}, "color": "red"}));
        let marks = |rows: &Rows, menu: &str| -> Vec<Option<Mark>> {
            sub(rows, menu).into_iter().flat_map(|sub| sub.items().map(|item| item.mark)).collect()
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
        assert!(has(&rows, "Delete 3 Objects") && has(&rows, "Copy Object IDs"));
        assert!(!has(&rows, "Edit") && !has(&rows, "Follow Files"));
        let arrange = sub(&rows, "Arrange").unwrap();
        assert!(has(arrange, "Group") && arrange.items().all(|item| !item.off));
        assert_eq!(labels(arrange).iter().filter(|label| label.starts_with("Align") || label.starts_with("Distribute")).count(), 8);
        let two = shown(&tiles[..2], |facts| facts.movable = 2);
        assert!(sub(&two, "Arrange").unwrap().items().any(|item| item.label == "Distribute Vertically" && item.off));
        let locked = shown(&tiles, |facts| facts.editable = false);
        for label in ["Arrange", "Content Zoom", "Delete 3 Objects", "Duplicate"] {
            assert!(!has(&locked, label), "{label}");
        }
    }
}
