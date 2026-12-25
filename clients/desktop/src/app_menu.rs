use super::shortcuts_config::{Action, Shortcuts};
use super::canvas_edit::{Arrange, ContentZoom, Edge};
use super::{
    ACCENT, Drag, GroupCommand, HAIRLINE, HIGHLIGHT, Keys, MUTED, PANEL, Replay, ShapeTool, Tool, Viewer,
    center, lifecycle, pixels, shortcut,
};
use crate::palette::rgb;
use gpui::{
    App, Bounds, Context, Div, Menu, MenuItem, MouseButton, MouseDownEvent, Pixels, ScrollHandle,
    Window, div, point, prelude::*, px, size,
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

pub(super) const MENUS: &[&str] = &["Easl", "File", "Edit", "View", "Board", "Object", "Code", "Window"];

/// A menu scrolled to its first item.
pub(super) const TOP: gpui::Point<Pixels> = gpui::Point { x: Pixels::ZERO, y: Pixels::ZERO };

fn actions(menu: &str) -> impl Iterator<Item = Action> + '_ {
    Action::ALL
        .iter()
        .copied()
        .filter(move |action| action.group() == menu)
}

pub(super) fn scroll_cue(scroll: ScrollHandle) -> impl IntoElement {
    gpui::canvas(|_, _, _| (), move |track, (), window, _| {
        let max = scroll.max_offset().y;
        let h = track.size.height;
        if max > px(0.) && h > px(0.) {
            let thumb = (h * (h / (h + max))).max(px(8.)).min(h);
            let top = track.top() + (h - thumb) * (-scroll.offset().y / max).clamp(0., 1.);
            let bounds = Bounds::new(point(track.left(), top), size(track.size.width, thumb));
            window.paint_quad(gpui::fill(track, rgb(HAIRLINE)));
            window.paint_quad(gpui::fill(bounds, rgb(MUTED)));
        }
    }).absolute().right_0().top_0().bottom_0().w(px(3.))
}

fn checked(action: Action, expanded: bool, hidden: bool, diagonal: bool, lasso: bool) -> bool {
    match action {
        Action::AllowExpandedZoom => expanded,
        Action::AllowDiagonalBoardScrolling => diagonal,
        Action::LassoSelection => lasso,
        Action::HideBoardChrome => hidden,
        _ => false,
    }
}

fn install(shortcuts: &Shortcuts, expanded: bool, hidden: bool, diagonal: bool, lasso: bool, follows: bool, cx: &App) {
    cx.set_menus(MENUS.iter().map(|&name| {
        let items = actions(name).map(|action| {
            // Display the chord without AppKit taking it away from a typing tile or recorder.
            let label = shortcuts.display(action).map_or_else(
                || action.label().to_owned(),
                |key| format!("{}    {key}", action.label()),
            );
            match arrangement(action) {
                Some(Arrange::Align { .. }) => MenuItem::action(label, InvokeAlign(action)),
                Some(Arrange::Distribute { .. }) => MenuItem::action(label, InvokeDistribute(action)),
                None => MenuItem::action(label, Invoke(action)).checked(
                    checked(action, expanded, hidden, diagonal, lasso) || action == Action::FollowFiles && follows,
                ),
            }
        });
        Menu::new(name).items(
            items.chain(
                (name == "Easl")
                    .then(|| MenuItem::os_submenu("Services", gpui::SystemMenuType::Services)),
            ),
        )
    }));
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
        install(&self.shortcuts, self.expanded_zoom(), self.hide_board_chrome, self.diagonal_scrolling(),
            self.lasso_selection(), self.follow_terminal().is_some_and(|tile| tile.terminal_follows), cx);
    }

    pub(super) fn expanded_zoom(&self) -> bool {
        self.zoom_clamp.is_none() && self.camera.expanded_zoom()
    }

    pub(super) fn menu_invoke(
        &mut self,
        command: &Invoke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_menu.take().is_some() {
            self.overlay_click = true;
        }
        self.here.take();
        self.dispatch_action(command.0, Asked::Menu, window, cx);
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
        if let Some(heading) = action.walk_heading() {
            self.step_walkthrough(heading, window, cx);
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
                self.show_settings_tab(super::settings_window::Tab::Appearance);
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
            Action::ReviewBranch if browse && self.drag.is_none() => self.review_branch(window, cx),
            Action::FollowFiles if browse && self.drag.is_none() => self.toggle_follow_files(),
            Action::ZoomContentIn if browse && self.drag.is_none() => self.zoom_content(ContentZoom::In),
            Action::ZoomContentOut if browse && self.drag.is_none() => self.zoom_content(ContentZoom::Out),
            Action::ResetContentZoom if browse && self.drag.is_none() => self.zoom_content(ContentZoom::To(1000)),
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
            Action::NewTerminal if browse && self.drag.is_none() => {
                let [x, y] = self.new_tile_middle(viewport, [660., 400.]);
                let middle = self.camera.screen_frame(super::Frame { x, y, w: 0., h: 0. });
                self.create_terminal(middle);
            }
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
            Action::MentionCurrent => self.stage_selection_mentions(cx),
            Action::RemoveLastMention => self.remove_last_staged_mention(cx),
            Action::ClearMentions => self.clear_staged_mentions(cx),
            Action::PasteMentions => self.paste_staged_mentions(cx),
            Action::EnterGroup if canvas => self.enter_selected_group(window),
            Action::ExitGroup => self.entered_group = None,
            Action::Delete if browse && !typing && self.drag.is_none() && !self.drawer => {
                self.delete_selection()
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
                self.camera.zoom_to(1., center(viewport));
            }
            Action::ZoomIn | Action::ZoomOut if !self.drag.as_ref().is_some_and(Drag::canvas) => {
                self.zoom_by(
                    if action == Action::ZoomIn { 1.25 } else { 0.8 },
                    center(viewport),
                    cx,
                );
            }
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

    pub(super) fn menu_key(
        &mut self,
        key: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(name) = shortcut(key) {
            match name {
                "escape" => self.open_menu = None,
                "left" | "right" => {
                    if let Some(index) = self.open_menu.as_mut() {
                        *index = (*index + if name == "right" { 1 } else { MENUS.len() - 1 })
                            % MENUS.len();
                        self.menu_scroll.set_offset(point(px(0.), px(0.)));
                    }
                }
                _ => return,
            }
            self.keyboard.focus(window, cx);
            cx.notify();
        }
    }

    // GPUI publishes menus but does not display a system menu bar on Linux or Windows.
    pub(super) fn menu_strip(&self, width: Pixels, cx: &Context<Self>) -> Option<Div> {
        if cfg!(target_os = "macos") {
            return None;
        }
        let item = self.chrome_text().px(44.);
        let compact = self.compact_footer(width) || item * MENUS.len() as f32 > width - px(24.);
        Some(
            div()
                .flex()
                .flex_none()
                .children(MENUS.iter().enumerate().map(|(index, &name)| {
                    div()
                        .when(compact, |button| button.flex_none().px_1().whitespace_nowrap())
                        .when(!compact, |button| button.w(item))
                        .text_center()
                        .rounded(px(3.))
                        .cursor_pointer()
                        .text_color(rgb(if self.open_menu == Some(index) {
                            ACCENT
                        } else {
                            MUTED
                        }))
                        .hover(|button| button.bg(rgb(HIGHLIGHT)))
                        .child(name)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                if event.click_count == 1
                                    && (viewer.open_menu.is_some()
                                        || !viewer.dialogs().into_iter().any(|open| open))
                                {
                                    viewer.open_menu =
                                        (viewer.open_menu != Some(index)).then_some(index);
                                    if viewer.open_menu.is_some() {
                                        viewer.menu_scroll.set_offset(point(px(0.), px(0.)));
                                        viewer.keyboard.focus(window, cx);
                                    }
                                    cx.notify();
                                }
                            }),
                        )
                })),
        )
    }

    pub(super) fn menu_popup(&self, window: &Window, cx: &Context<Self>) -> Option<impl IntoElement> {
        let index = self.open_menu?;
        let movable = if MENUS[index] == "Edit" { self.arrange_count() } else { 0 };
        let follow = self.follow_terminal().map(|tile| tile.terminal_follows);
        let size = window.viewport_size();
        let available = size.width;
        let margin = px(12.).min(available / 2.);
        let chrome = self.chrome_text();
        let footer = pixels(self.footer_height(available));
        let width = chrome.px(384.).min(available - margin * 2.);
        // The slim footer has one button for all menus, so their names go below the open one's items.
        let slim = self.slim_footer();
        let names = slim.then(|| self.menu_strip(available, cx)).flatten();
        let left = if slim { px(8.) } else { (px(12.) + chrome.px(44.) * index as f32).min(available - width - margin) };
        let strip = if slim { chrome.px(30.) } else { px(0.) };
        let mut height = (size.height - footer - strip).max(px(0.));
        let row_height = chrome.px(26.);
        let whole_rows = width == chrome.px(384.) && height >= row_height + px(10.);
        if whole_rows {
            // Match the panel's 4 px padding and 1 px border at each end.
            height = row_height * ((height - px(10.)) / row_height).floor() + px(10.);
        }
        let rows = div()
            .id(("app-menu", index))
            .max_h((height - px(2.)).max(px(0.)))
            .overflow_y_scroll()
            .track_scroll(&self.menu_scroll)
            .p_1()
            .text_size(chrome.px(12.))
            .children(
                actions(MENUS[index]).map(|action| {
                    let enabled = arrangement(action).is_none_or(|command| movable >= command.minimum());
                    let enabled = enabled && (action != Action::FollowFiles || follow.is_some());
                    div()
                        .flex_none()
                        .px_2()
                        .when(whole_rows, |row| row.h(row_height).items_center())
                        .when(!whole_rows, |row| row.py_1())
                        .flex()
                        .justify_between()
                        .gap_2()
                        .when(enabled, |row| row.cursor_pointer().hover(|row| row.bg(rgb(HIGHLIGHT))))
                        .when(!enabled, |row| row.text_color(rgb(MUTED)))
                        .rounded(px(3.))
                        .child(div().min_w_0().child(format!(
                            "{}{}",
                            if (action == Action::FollowFiles && follow == Some(true))
                                || checked(action, self.expanded_zoom(), self.hide_board_chrome, self.diagonal_scrolling(), self.lasso_selection())
                            {
                                "✓ "
                            } else {
                                ""
                            },
                            action.label()
                        )))
                        .children(
                            self.shortcuts
                                .display(action)
                                .map(|key| div().flex_none().text_color(rgb(MUTED)).child(key)),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                if enabled && event.click_count == 1 {
                                    viewer.menu_invoke(&Invoke(action), window, cx);
                                    cx.notify();
                                }
                            }),
                        )
                }),
            );
        Some(
            div()
                .absolute()
                .bottom(footer)
                .left(left)
                .w(width)
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(HAIRLINE))
                .bg(rgb(PANEL))
                .child(rows)
                .child(div().absolute().right_1().top_1().bottom(strip + px(4.)).w(px(3.))
                    .child(scroll_cue(self.menu_scroll.clone())))
                .children(names.map(|names| {
                    div().h(strip).flex().items_center().justify_center().border_t_1().border_color(rgb(HAIRLINE))
                        .text_size(chrome.px(11.)).child(names)
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use easl_desktop::Camera;

    #[test]
    fn zoom_menu_starts_unchecked_and_tracks_the_camera_limit() {
        let mut camera = Camera::default();
        let anchor = [320., 240.];
        let world = camera.world(anchor);
        assert!(!checked(Action::AllowExpandedZoom, camera.expanded_zoom(), false, false, false));
        camera.zoom_to(4., anchor);
        assert_eq!(Action::AllowExpandedZoom.label(), "Allow Board Zoom Past 100%");
        assert_eq!(camera.zoom(), 1.);
        camera.set_expanded_zoom(true, anchor);
        assert!(checked(Action::AllowExpandedZoom, camera.expanded_zoom(), false, false, false));
        camera.zoom_to(6., anchor);
        assert_eq!(camera.zoom(), 4.);
        camera.set_expanded_zoom(false, anchor);
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(camera.world(anchor), world);
        assert!(!checked(Action::AllowExpandedZoom, camera.expanded_zoom(), false, false, false));
    }
}
