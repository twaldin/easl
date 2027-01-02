use super::shortcuts_config::Action;
use super::canvas_edit::{Arrange, ContentZoom, Edge};
use super::context_menu::align;
use super::icons::{self, Icon};
use super::menu::{Anchor, Does, Mark, Menu, Place, Rows};
use super::{
    Drag, GroupCommand, HIGHLIGHT, INK, Keys, MUTED, Replay, ShapeTool, Tool, Viewer, lifecycle, pixels, style::control,
};
use crate::palette::{OUTLINE, rgb};
use easl_desktop::Kind;
use gpui::{
    App, Bounds, Context, Div, MenuItem, MouseButton, MouseDownEvent, Pixels, ScrollHandle, Window, div, point, prelude::*, px,
    size,
};

/// What asked for a command. While a tile has the keys, its own keys come before the board's
/// commands. An item of a context menu always means the selection.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Asked {
    Key,
    Menu,
    Context,
}

#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = desktop, no_json)]
pub(super) struct Invoke(pub Action);

#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = desktop, no_json)]
pub(super) struct InvokeAlign(pub Action);

#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = desktop, no_json)]
pub(super) struct InvokeDistribute(pub Action);

fn arrangement(action: Action) -> Option<Arrange> {
    use Action::*;
    let (vertical, edge) = match action {
        AlignLeft => (false, Edge::Start),
        AlignCenter => (false, Edge::Middle),
        AlignRight => (false, Edge::End),
        AlignTop => (true, Edge::Start),
        AlignMiddle => (true, Edge::Middle),
        AlignBottom => (true, Edge::End),
        DistributeHorizontally | DistributeVertically => {
            return Some(Arrange::Distribute { vertical: action == DistributeVertically });
        }
        _ => return None,
    };
    Some(Arrange::Align { vertical, edge })
}

/// The commands of a menu between two of its rules, or the name of the submenu that holds them.
type Section = (&'static str, &'static [Action]);

mod table {
    use super::{Action::*, Section};

    pub const NEW: &[Section] =
        &[("", &[NewTerminal, NewNote, NewBrowser, NewHtml, OpenFileAsCode, ReviewChanges])];
    pub const GO: &[Section] = &[("", &[GoTo, Find, GoToNextNeedsYou])];
    pub const APP: &[Section] = &[("", &[Settings, CheckForUpdates, ClearBrowsingData, Quit])];
    pub const FILE: &[Section] = &[
        ("", &[OpenBoard, NewBoard, OpenBoardFolder, OpenRemote]),
        ("", &[ReviewBranch]),
        ("", &[SaveAsPng, SaveNoteMarkdown, OpenPageInBrowser, SavePagePdf]),
        ("", &[CloseTile, CloseBoard]),
        ("", &[Minimize, Close]),
    ];
    pub const EDIT: &[Section] = &[
        ("", &[Undo, Redo]),
        ("", &[Copy, Paste, Duplicate, Delete, SelectAll]),
        ("", &[CopyAsImage, CopyNoteMarkdown]),
        ("", &[WritePrompt, MentionCurrent, PasteMentions, RemoveLastMention, ClearMentions]),
    ];
    pub const VIEW: &[Section] = &[
        ("", &[ZoomIn, ZoomOut, ZoomInToPreset, ZoomOutToPreset, ActualSize, ZoomFit]),
        ("", &[NavigateBack, NavigateForward, PreviousTile, NextTile]),
        (STEP, &[StepLeft, StepRight, StepUp, StepDown]),
        ("", &[AllowExpandedZoom, AllowDiagonalBoardScrolling, LassoSelection]),
        ("", &[HideBoardChrome, ClearAttention]),
        (TEXT_SIZE, &[IncreaseChromeTextSize, DecreaseChromeTextSize, ResetChromeTextSize]),
    ];
    pub const OBJECT: &[Section] = &[
        ("", &[Group, Ungroup, EnterGroup, ExitGroup]),
        ("", &[BringToFront, SendToBack]),
        (ALIGN, &[AlignLeft, AlignCenter, AlignRight, AlignTop, AlignMiddle, AlignBottom, DistributeHorizontally, DistributeVertically]),
        ("Content Zoom", &[ZoomContentIn, ZoomContentOut, ResetContentZoom]),
        ("", &[Address, ReloadPage]),
        ("", &[FollowFiles, Inspect, CopyObjectIDs, LeaveTile]),
    ];
    pub const DRAW: &[Section] = &[("", &[Select, Move, Rectangle, Ellipse, Arrow, Text, Draw])];
    pub const CODE: &[Section] = &[("", &[GoToDefinition, OpenDefinitionInNewTile, FindReferences, ShowOutline]), ("", &[EditHere])];

    pub const ALIGN: &str = "Align";
    pub const STEP: &str = "Step Through the Board";
    pub const TEXT_SIZE: &str = "Text Size";
}

/// The menus that the app menu holds.
const MORE: [(&str, Icon, &[Section]); 6] = [
    ("File", icons::FOLDER, table::FILE), ("Edit", icons::DRAW, table::EDIT), ("View", icons::EYE, table::VIEW),
    ("Object", icons::LAYERS, table::OBJECT), ("Draw", icons::RECTANGLE, table::DRAW), ("Code", icons::CODE, table::CODE),
];

/// The names of the menu bar: that of macOS, and the one in the full footer.
const BAR: [&str; 7] = ["Easl", "File", "Edit", "View", "Object", "Draw", "Code"];

/// What the menu `name` of the bar holds. It has no menu around it, so what that begins with goes along.
fn bar(name: &str) -> impl Iterator<Item = &'static Section> {
    let before = match name {
        "Easl" => table::APP,
        "File" => table::NEW,
        "View" => table::GO,
        _ => &[],
    };
    let own = MORE.iter().find(|(menu, ..)| *menu == name).map_or(&[][..], |(.., sections)| sections);
    before.iter().chain(own)
}

/// Every command, by the menu that has it.
pub(super) fn commands() -> impl Iterator<Item = (&'static str, Action)> {
    BAR.iter().flat_map(|&name| bar(name).flat_map(move |(_, actions)| actions.iter().map(move |&action| (name, action))))
}

/// The icon of `action` where it is among others that all have one.
pub(super) fn icon(action: Action) -> Option<Icon> {
    use Action::*;
    Some(match action {
        NewTerminal => icons::TERMINAL,
        NewNote => icons::NOTE,
        NewBrowser => icons::GLOBE,
        NewHtml => icons::PAGE,
        OpenFileAsCode => icons::CODE,
        ReviewChanges => icons::CHANGES,
        GoTo => icons::ARROW,
        Find => icons::SEARCH,
        GoToNextNeedsYou => icons::BELL,
        Settings => icons::SETTINGS,
        CheckForUpdates => icons::UPDATE,
        Quit => icons::QUIT,
        Select => icons::SELECT,
        Move => icons::MOVE,
        Rectangle => icons::RECTANGLE,
        Ellipse => icons::ELLIPSE,
        Arrow => icons::ARROW,
        Text => icons::TEXT,
        Draw | EditHere => icons::DRAW,
        Copy => icons::COPY,
        Paste => icons::PASTE,
        Duplicate => icons::DUPLICATE,
        Delete => icons::TRASH,
        SelectAll | Ungroup => icons::DASHED,
        CopyAsImage => icons::IMAGE,
        CopyNoteMarkdown => icons::NOTE,
        SaveAsPng | SaveNoteMarkdown | SavePagePdf | SendToBack => icons::UPDATE,
        OpenPageInBrowser => icons::EXTERNAL,
        ClearBrowsingData => icons::TRASH,
        BringToFront => icons::FRONT,
        MentionCurrent => icons::AT,
        Inspect => icons::INFO,
        CopyObjectIDs => icons::NUMBER,
        ZoomFit => icons::FIT,
        Group => icons::GROUP,
        EnterGroup => icons::ENTER,
        ExitGroup | LeaveTile => icons::QUIT,
        ClearAttention => icons::BELL,
        GoToDefinition => icons::ARROW,
        OpenDefinitionInNewTile => icons::EXTERNAL,
        FindReferences => icons::SEARCH,
        ShowOutline => icons::LIST,
        FollowFiles => icons::LINK,
        ReloadPage => icons::RESTART,
        Address => icons::DRAW,
        _ => return None,
    })
}

pub(super) fn scroll_cue(scroll: ScrollHandle) -> impl IntoElement {
    gpui::canvas(|_, _, _| (), move |track, (), window, _| {
        let max = scroll.max_offset().y;
        let h = track.size.height;
        if max > px(0.) && h > px(0.) {
            let thumb = (h * (h / (h + max))).max(px(8.)).min(h);
            let top = track.top() + (h - thumb) * (-scroll.offset().y / max).clamp(0., 1.);
            let bounds = Bounds::new(point(track.left(), top), size(track.size.width, thumb));
            window.paint_quad(gpui::fill(bounds, rgb(OUTLINE)).corner_radii(track.size.width / 2.));
        }
    }).absolute().right_0().top_0().bottom_0().w(px(3.))
}


pub(super) fn tool(action: Action, writable: bool) -> Option<Tool> {
    if action == Action::Select {
        return Some(Tool::Select);
    }
    writable.then_some(())?;
    Some(match action {
        Action::Move => Tool::Move,
        Action::Rectangle => Tool::Shape(ShapeTool::Rect),
        Action::Ellipse => Tool::Shape(ShapeTool::Ellipse),
        Action::Arrow => Tool::Arrow,
        Action::Text => Tool::Shape(ShapeTool::Text),
        Action::Draw => Tool::Draw,
        _ => return None,
    })
}

impl Viewer {
    pub(super) fn refresh_shortcut_menu(&self, cx: &App) {
        let item = |&action: &Action| {
            // Display the chord without AppKit taking it away from a typing tile or recorder.
            let label = self.shortcuts.display(action).map_or_else(
                || action.label().to_owned(),
                |key| format!("{}    {key}", action.label()),
            );
            match arrangement(action) {
                Some(Arrange::Align { .. }) => MenuItem::action(label, InvokeAlign(action)),
                Some(Arrange::Distribute { .. }) => MenuItem::action(label, InvokeDistribute(action)),
                None => MenuItem::action(label, Invoke(action)).checked(self.checked(action)),
            }
        };
        cx.set_menus(BAR.iter().map(|&name| {
            let mut items = Vec::new();
            for &(within, actions) in bar(name) {
                if !items.is_empty() {
                    items.push(MenuItem::separator());
                }
                if within.is_empty() {
                    items.extend(actions.iter().map(item));
                } else {
                    items.push(MenuItem::submenu(gpui::Menu::new(within).items(actions.iter().map(item))));
                }
            }
            if name == "Easl" {
                items.push(MenuItem::os_submenu("Services", gpui::SystemMenuType::Services));
            }
            gpui::Menu::new(name).items(items)
        }));
    }

    pub(super) fn expanded_zoom(&self) -> bool {
        self.zoom_clamp.is_none() && self.camera.expanded_zoom()
    }

    /// Whether `action` is a choice that is on.
    fn checked(&self, action: Action) -> bool {
        match action {
            Action::AllowExpandedZoom => self.expanded_zoom(),
            Action::AllowDiagonalBoardScrolling => self.diagonal_scrolling(),
            Action::LassoSelection => self.lasso_selection(),
            Action::HideBoardChrome => self.hide_board_chrome,
            Action::FollowFiles => self.follow_terminal().is_some_and(|tile| tile.terminal_follows),
            _ => false,
        }
    }

    pub(super) fn menu_invoke(
        &mut self,
        command: &Invoke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.close_menu() {
            self.overlay_click = true;
        }
        self.here.take();
        self.dispatch_action(command.0, Asked::Menu, window, cx);
    }

    /// A command that was chosen by its name, for the selection.
    pub(super) fn menu_command(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        self.here.take();
        self.dispatch_action(action, Asked::Context, window, cx);
    }

    pub(super) fn app_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.here.take();
        self.dispatch_action(action, Asked::Key, window, cx);
    }

    pub(super) fn dispatch_action(
        &mut self,
        action: Action,
        asked: Asked,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if action == Action::GoTo {
            self.open_go_to(window, cx);
            return;
        }
        if self.dialogs().into_iter().any(|open| open) {
            return;
        }
        self.finish_glide();
        if let Some(heading) = action.walk_heading() {
            self.step_walkthrough(heading, window, cx);
            return;
        }
        if self.text_action(action, window, cx) {
            return;
        }
        let viewport = self.viewport(window);
        let typing = asked != Asked::Context
            && (self.terminals.typing().is_some() || self.browsers.typing(self.selection.single()));
        let browse = matches!(self.answering.keys(), Keys::Browse);
        // The work panel stays open beside the board, so what begins new work there takes the keys back.
        if self.drawer && browse && (action.is_drawing() || matches!(action, Action::NewNote | Action::NewTerminal
            | Action::NewBrowser | Action::NewHtml | Action::ReviewChanges | Action::ReviewBranch))
        {
            self.set_drawer(false);
        }
        let canvas = !typing
            && !self.navigation_takes_text()
            && self.drag.is_none()
            && !self.drawer;
        match action {
            Action::Settings => {
                self.release_composer();
                self.show_settings_tab(super::settings_window::Tab::Theme);
                self.keyboard.focus(window, cx);
                self.space_down = false;
                self.drag = None;
                self.terminals.cancel_scroll(&self.browsers);
            }
            Action::CheckForUpdates => self.check_updates(cx),
            Action::Quit | Action::Close => window.remove_window(),
            Action::Minimize => window.minimize_window(),
            Action::NewBoard if browse => self.board_action(lifecycle::Action::New, window, cx),
            Action::OpenBoardFolder if browse => {
                self.board_action(lifecycle::Action::Open, window, cx)
            }
            Action::CloseTile if browse && self.drag.is_none() => {
                if self.drawer {
                    self.toggle_work(cx);
                } else if self.selection.len() == 0 {
                    self.close_shown_tab(window, cx);
                } else {
                    self.close_tiles(true, window, cx);
                }
            }
            Action::CloseBoard if browse => self.board_action(lifecycle::Action::Close, window, cx),
            Action::OpenBoard if browse => self.open_switcher(window, cx),
            Action::OpenRemote if browse => self.open_connect(window, cx),
            Action::Find if browse && !typing && self.in_code_find(window, cx, true) => {}
            Action::Find if browse => self.open_find(window, cx),
            Action::GoToNextNeedsYou => self.next_needs_you(window, cx),
            Action::ClearAttention if browse => self.clear_attention(cx),
            Action::NavigateBack => self.navigate(super::nav_history::Step::Back, window, cx),
            Action::NavigateForward => self.navigate(super::nav_history::Step::Forward, window, cx),
            Action::OpenFileAsCode if browse && self.drag.is_none() => {
                self.open_code_picker(window, cx);
            }
            Action::ReviewChanges if browse && self.drag.is_none() => {
                self.review_changes("HEAD", window, cx);
            }
            Action::ReviewBranch if browse && self.drag.is_none() => self.review_branch(None, window, cx),
            Action::FollowFiles if browse && self.drag.is_none() => self.toggle_follow_files(),
            // Also while an answer is written in its own tile.
            Action::ZoomContentIn | Action::ZoomContentOut | Action::ResetContentZoom
                if self.drag.is_none() && (browse || self.answering.place == crate::answering::Place::Tile) =>
            {
                self.zoom_content(match action {
                    Action::ZoomContentIn => ContentZoom::In,
                    Action::ZoomContentOut => ContentZoom::Out,
                    _ => ContentZoom::To(1000),
                });
            }
            Action::GoToDefinition | Action::OpenDefinitionInNewTile | Action::FindReferences | Action::ShowOutline
                if canvas =>
            {
                self.code_command(action, window, cx);
            }
            Action::EditHere if canvas => self.edit_selected_file(window, cx),
            Action::CopyAsImage | Action::SaveAsPng if canvas => {
                self.picture_selection(action == Action::SaveAsPng, window, cx);
            }
            Action::SaveNoteMarkdown if canvas => self.save_note_markdown(cx),
            Action::OpenPageInBrowser => {
                if let Some(url) = self.selected_browser_url() {
                    cx.open_url(url);
                }
            }
            Action::SavePagePdf => self.save_browser_pdf(cx),
            Action::ClearBrowsingData => self.clear_browser_data(window, cx),
            Action::WritePrompt if self.drag.is_none() && !self.composer.focused() => {
                if self.hide_board_chrome && self.scene.is_some() {
                    self.hide_board_chrome = false;
                    self.refresh_shortcut_menu(cx);
                }
                self.focus_composer(window, cx);
                self.latch_key();
            }
            Action::LeaveTile => self.leave_tile(window, cx),
            Action::NewBrowser if browse && self.drag.is_none() => self.new_browser(window, cx),
            Action::NewHtml if browse && self.drag.is_none() => self.new_html_tile(window, cx),
            Action::NewTerminal if browse && self.drag.is_none() => self.create_terminal(window, cx),
            Action::NewNote if browse && self.drag.is_none() => self.new_note(window, cx),
            Action::Address => self.focus_browser_address(window, cx),
            Action::ReloadPage => self.reload_browser(window, cx),
            Action::Undo | Action::Redo if browse && !self.drawer => {
                let replay = if action == Action::Undo {
                    Replay::Undo
                } else {
                    Replay::Redo
                };
                if !self.browser_replay(replay, false, window, cx)
                    && !self.drag.as_ref().is_some_and(Drag::canvas)
                {
                    self.replay_board_edit(replay);
                }
            }
            Action::SelectAll if canvas => self.select_all(),
            Action::Copy if canvas => self.copy_canvas_objects(cx),
            Action::Paste if canvas => self.paste_canvas_objects(window, cx),
            Action::Duplicate if canvas => self.duplicate_canvas_objects(window, cx),
            Action::CopyNoteMarkdown => self.copy_note_markdown(cx),
            Action::CopyObjectIDs => self.copy_object_ids(cx),
            Action::Inspect if canvas => self.inspect_selection(),
            Action::MentionCurrent => self.mention_current(cx),
            Action::RemoveLastMention => self.remove_last_staged_mention(cx),
            Action::ClearMentions => self.clear_staged_mentions(cx),
            Action::PasteMentions => self.paste_staged_mentions(cx),
            Action::EnterGroup if canvas => self.enter_selected_group(window),
            Action::ExitGroup => self.entered_group = None,
            Action::Delete if browse && !typing && self.drag.is_none() && !self.drawer => {
                self.close_tiles(false, window, cx);
            }
            Action::Group | Action::Ungroup
                if browse && !typing && self.drag.is_none() && !self.drawer =>
            {
                self.group_selection(if action == Action::Group {
                    GroupCommand::Group
                } else {
                    GroupCommand::Ungroup
                });
            }
            Action::BringToFront | Action::SendToBack
                if !self.navigation_takes_text()
                    && (asked == Asked::Menu || !typing)
                    && self.drag.is_none()
                    && !self.drawer =>
            {
                self.restack_selection(action == Action::BringToFront);
            }
            Action::HideBoardChrome if self.drag.is_none() => {
                self.hide_board_chrome = !self.hide_board_chrome;
                if self.hide_board_chrome {
                    self.release_composer();
                }
                self.refresh_shortcut_menu(cx);
            }
            Action::AllowExpandedZoom => self.toggle_zoom_limit(window, cx),
            Action::AllowDiagonalBoardScrolling => self.toggle_diagonal_scrolling(cx),
            Action::LassoSelection => self.toggle_lasso_selection(cx),
            Action::IncreaseChromeTextSize | Action::DecreaseChromeTextSize | Action::ResetChromeTextSize => {
                self.adjust_chrome_text(action);
            }
            Action::ActualSize
                if self.zoom_clamp.is_none() && !self.drag.as_ref().is_some_and(Drag::canvas) =>
            {
                self.zoom_level(1., viewport);
            }
            Action::ZoomIn | Action::ZoomOut if !self.drag.as_ref().is_some_and(Drag::canvas) => {
                self.zoom_step(action == Action::ZoomIn, viewport, cx);
            }
            Action::ZoomInToPreset | Action::ZoomOutToPreset
                if self.zoom_clamp.is_none() && !self.drag.as_ref().is_some_and(Drag::canvas) =>
            {
                self.zoom_to_preset(action == Action::ZoomInToPreset, viewport)
            }
            Action::PreviousTile => self.step_tile_bar(-1, super::tile_bar::StepOrigin::Click, window, cx),
            Action::NextTile => self.step_tile_bar(1, super::tile_bar::StepOrigin::Click, window, cx),
            Action::ZoomFit
                if self.zoom_clamp.is_none() && !self.drag.as_ref().is_some_and(Drag::canvas) =>
            {
                self.fit_board(viewport)
            }
            drawing if drawing.is_drawing() && browse && !self.drawer => {
                if let Some(tool) = tool(drawing, self.edit_scene().is_some())
                    && self.tool != tool
                {
                    self.set_tool(tool);
                }
            }
            _ if canvas => {
                let Some(command) = arrangement(action) else { return };
                self.arrange_selection(command);
            }
            _ => return,
        }
        cx.notify();
    }

    pub(super) fn app_shortcut(&self, key: &gpui::Keystroke) -> Option<Action> {
        self.shortcuts.lookup(key).or_else(|| {
            (self.shortcuts.is_default(Action::Redo)
                && Replay::shortcut(key) == Some(Replay::Redo)
                && key.key == "y")
                .then_some(Action::Redo)
        })
    }

    /// Whether `action` can do something now.
    pub(super) fn offers(&self, action: Action) -> bool {
        use Action::*;
        let editable = || self.writable_scene().is_some_and(|scene| !scene.closed);
        let one = || self.scene.as_ref()?.object(self.selection.single()?);
        let some = self.selection.len() > 0;
        match action {
            NewTerminal | NewNote | NewBrowser | NewHtml | OpenFileAsCode | ReviewChanges | ReviewBranch | Paste | Undo | Redo
            | Move | Rectangle | Ellipse | Arrow | Text | Draw => editable(),
            Duplicate | Delete | BringToFront | SendToBack => some && editable(),
            NewBoard | OpenBoardFolder => self.connection.local(),
            CloseBoard => self.connection.local() && self.can_close(),
            OpenRemote => self.connection.enabled,
            Copy => self.scene.as_ref().is_some_and(|scene| super::canvas_clipboard::copies(scene, &self.selection)),
            CopyAsImage | SaveAsPng => some && crate::offscreen::DRAWS,
            CopyNoteMarkdown | SaveNoteMarkdown => one().is_some_and(|tile| tile.kind == Kind::Note),
            OpenPageInBrowser => self.selected_browser_url().is_some(),
            SavePagePdf => self.selected_browser_page().is_some(),
            ClearBrowsingData => self.selected_browser_host().is_some(),
            CopyObjectIDs | Inspect | MentionCurrent => some,
            RemoveLastMention | ClearMentions => self.has_mentions(),
            Group | Ungroup => {
                let command = if action == Group { GroupCommand::Group } else { GroupCommand::Ungroup };
                self.writable_scene().is_some_and(|scene| command.action(&self.selection, scene).is_ok())
            }
            EnterGroup => one().is_some_and(|tile| tile.kind == Kind::Group),
            ExitGroup => self.entered_group.is_some(),
            ZoomContentIn | ZoomContentOut | ResetContentZoom => self.writable_scene()
                .is_some_and(|scene| self.selection.objects(scene).any(|tile| ContentZoom::level(tile).is_some())),
            Address | ReloadPage => one().is_some_and(|tile| tile.kind == Kind::Browser),
            FollowFiles => self.follow_terminal().is_some(),
            LeaveTile => self.terminals.typing().is_some() || self.browsers.typing(self.selection.single()),
            GoToDefinition | OpenDefinitionInNewTile | FindReferences | ShowOutline | EditHere => {
                one().is_some_and(|tile| tile.kind == Kind::Code)
            }
            NavigateBack => self.history_destination(super::nav_history::Step::Back).is_some(),
            NavigateForward => self.history_destination(super::nav_history::Step::Forward).is_some(),
            ClearAttention => self.scene.as_ref().is_some_and(|scene| !scene.attention().is_empty()),
            _ => arrangement(action).is_none_or(|command| self.arrange_count() >= command.minimum()),
        }
    }

    fn fill<'a>(&self, rows: &mut Rows, sections: impl IntoIterator<Item = &'a Section>) {
        for (within, actions) in sections {
            rows.rule();
            if *within == table::ALIGN {
                let mut lines = Rows::default();
                align(&mut lines, self.arrange_count());
                rows.more(*within, lines);
            } else if within.is_empty() {
                let begins = [table::NEW, table::GO, table::APP, table::DRAW].iter().any(|menu| menu.iter().any(|(_, own)| own == actions));
                self.fill_section(rows, begins, actions);
            } else {
                let mut lines = Rows::default();
                self.fill_section(&mut lines, false, actions);
                rows.more(*within, lines);
            }
        }
    }

    fn fill_section(&self, rows: &mut Rows, icons: bool, actions: &[Action]) {
        for &action in actions {
            let row = rows.run(action).check(self.checked(action)).only(self.offers(action));
            if icons && let Some(icon) = icon(action) {
                row.icon(icon);
            }
            if action == Action::CheckForUpdates {
                row.says(env!("CARGO_PKG_VERSION"));
            }
        }
    }

    pub(super) fn renew_items(&mut self, window: &Window) {
        fn renew(rows: &mut Rows, viewer: &Viewer, window: &Window) {
            let slim = !rows.marked();
            for item in rows.items_mut() {
                match &mut item.does {
                    &mut Ok(Does::Run(action)) => {
                        item.off = !viewer.offers(action);
                        if matches!(item.mark, None | Some(Mark::Check)) {
                            item.check(viewer.checked(action));
                        }
                    }
                    Ok(_) => {}
                    Err(rows) => renew(rows, viewer, window),
                }
            }
            if slim && rows.marked() {
                viewer.measure(rows, false, window);
            }
        }
        if let Some(mut menu) = self.menu.take_if(|menu| menu.asked == Asked::Menu) {
            renew(&mut menu.rows, self, window);
            self.menu = Some(menu);
        }
    }

    /// All that the app can do: what begins something and what finds it at once, the rest a step away.
    fn app_rows(&self) -> Rows {
        let mut rows = Rows::default();
        self.fill(&mut rows, table::NEW.iter().chain(table::GO));
        rows.rule();
        for (name, icon, sections) in MORE {
            let mut more = Rows::default();
            self.fill(&mut more, sections);
            rows.more(name, more).icon(icon);
        }
        self.fill(&mut rows, table::APP);
        rows
    }

    /// Opens the app menu, or closes the open menu.
    pub(super) fn toggle_app_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_menu(Self::app_rows, |bar| &bar.app, false, window, cx);
    }

    pub(super) fn app_menu_from_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.slim_footer() {
            self.toggle_app_menu(window, cx);
        } else {
            self.show_bar_menu(0, window, cx);
        }
        if let Some(menu) = &mut self.menu {
            menu.first();
        }
    }

    /// Whether a plain key is the board's, and not a program's, a page's or a text field's.
    pub(super) fn board_has_keys(&self, window: &Window) -> bool {
        self.keyboard.is_focused(window) && self.terminals.typing().is_none() && self.browser_typing(window).is_none()
            && !self.navigation_takes_text()
    }

    /// Opens the menu of `rows` above its button in the bottom bar, or closes the open menu.
    pub(super) fn toggle_menu(
        &mut self, rows: impl FnOnce(&Self) -> Rows, button: fn(&Buttons) -> &Place, right: bool, window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.close_menu() && !self.dialogs().into_iter().any(|open| open) {
            let anchor = Anchor::Above(self.over_bar(button(&self.buttons).get(), window), right);
            self.show_menu(Menu::new(rows(self), anchor, Asked::Menu), window, cx);
        }
        cx.notify();
    }

    /// `button` as high as the bottom bar, which a menu that opens from it leaves in sight.
    pub(super) fn over_bar(&self, button: Bounds<Pixels>, window: &Window) -> Bounds<Pixels> {
        let space = window.viewport_size();
        Bounds::from_corners(point(button.left(), space.height - pixels(self.footer_height(space.width))), button.bottom_right())
    }

    /// Opens the menu of the full footer that comes after `from`, or before it.
    pub(super) fn open_bar_menu(&mut self, from: usize, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.show_bar_menu((from + if forward { 1 } else { BAR.len() - 1 }) % BAR.len(), window, cx);
        if let Some(menu) = &mut self.menu {
            menu.first();
        }
    }

    fn show_bar_menu(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu();
        let mut rows = Rows::default();
        self.fill(&mut rows, bar(BAR[index]));
        let anchor = Anchor::Above(self.over_bar(self.buttons.bar[index].get(), window), false);
        let mut menu = Menu::new(rows, anchor, Asked::Menu);
        menu.bar = Some(index);
        self.show_menu(menu, window, cx);
    }

    // GPUI publishes menus but does not display a system menu bar on Linux or Windows.
    pub(super) fn menu_strip(&self, width: Pixels, cx: &Context<Self>) -> Option<Div> {
        if cfg!(target_os = "macos") {
            return None;
        }
        let item = self.chrome_text().px(44.);
        let compact = self.compact_footer(width) || item * BAR.len() as f32 > width - px(24.);
        let open = self.menu.as_ref().and_then(|menu| menu.bar);
        Some(
            div()
                .flex()
                .flex_none()
                .children(BAR.iter().enumerate().map(|(index, &name)| {
                    div()
                        .relative()
                        .when(compact, |button| button.flex_none().px_1().whitespace_nowrap())
                        .when(!compact, |button| button.w(item))
                        .text_center()
                        .rounded(control())
                        .cursor_pointer()
                        .text_color(rgb(if open == Some(index) { INK } else { MUTED }))
                        .when(open == Some(index), |button| button.bg(rgb(HIGHLIGHT)))
                        .hover(|button| button.bg(rgb(HIGHLIGHT)))
                        .child(self.buttons.bar[index].follow())
                        .child(name)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |viewer, _: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                if !viewer.dialogs().into_iter().any(|open| open) {
                                    viewer.show_bar_menu(index, window, cx);
                                }
                            }),
                        )
                })),
        )
    }
}

/// The buttons of the bottom bar that have a menu.
#[derive(Default)]
pub(super) struct Buttons {
    pub app: Place,
    pub host: Place,
    pub zoom: Place,
    bar: [Place; BAR.len()],
}

#[cfg(test)]
mod tests {
    use super::*;
    use easl_desktop::Camera;

    #[test]
    fn every_command_is_in_one_menu() {
        let mut held: Vec<_> = commands().map(|(_, action)| action).collect();
        held.sort();
        let mut all = Action::ALL.to_vec();
        all.sort();
        assert_eq!(held, all);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_app_menu_reaches_every_command_by_its_keys() {
        super::super::tests::with_keyboard_board(serde_json::json!([]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                fn names(rows: &Rows, all: &mut Vec<String>) {
                    for item in rows.items() {
                        all.push(item.label.to_string());
                        if let Err(rows) = &item.does {
                            names(rows, all);
                        }
                    }
                }
                let mut all = Vec::new();
                names(&viewer.app_rows(), &mut all);
                for action in Action::ALL {
                    assert!(all.iter().any(|name| name == action.label()), "{action:?}");
                }

                let mut press = |viewer: &mut Viewer, keys: &'static str| for key in keys.split(' ') {
                    if viewer.menu.is_none() {
                        viewer.app_menu_from_key(window, cx);
                    }
                    viewer.menu_key(&gpui::Keystroke::parse(key).unwrap(), false, window, cx);
                };
                press(viewer, "v i e right l a enter");
                assert!(viewer.menu.is_none() && viewer.lasso_selection());

                // Back in the first menu, which Esc then closes.
                press(viewer, "v i e right l a left");
                assert!(viewer.menu.is_some());
                press(viewer, "escape");
                assert!(viewer.menu.is_none());
            }).unwrap();
        });
    }

    #[test]
    fn the_board_goes_back_to_100_percent_once_it_may_not_zoom_further() {
        let mut camera = Camera::default();
        let anchor = [320., 240.];
        let world = camera.world(anchor);
        camera.zoom_to(4., anchor);
        assert_eq!(camera.zoom(), 1.);
        camera.set_expanded_zoom(true, anchor);
        camera.zoom_to(6., anchor);
        assert_eq!(camera.zoom(), 4.);
        camera.set_expanded_zoom(false, anchor);
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(camera.world(anchor), world);
    }
}
