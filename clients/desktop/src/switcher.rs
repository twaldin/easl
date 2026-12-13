use super::{Availability, Viewer, short_line};
use crate::palette::{FOCUS_RING, HAIRLINE, HIGHLIGHT, INK, MUTED, PANEL, RAISED, TILE};
use easl_desktop::{BoardTarget, OpenBoard};
use gpui::{
    Context, Div, Keystroke, MouseButton, MouseDownEvent, ScrollHandle, Task, Window, div,
    prelude::*, px, rgb, rgba,
};
use std::path::Path;

enum List {
    Loading,
    Ready(Vec<OpenBoard>),
    Failed(String),
}

pub(super) struct Switcher {
    list: List,
    filter: String,
    matches: Vec<usize>,
    cursor: usize,
    scroll: ScrollHandle,
    _load: Task<()>,
}

pub(super) fn opens(stroke: &Keystroke) -> bool {
    let mods = stroke.modifiers;
    if mods.alt || mods.shift {
        return false;
    }
    match stroke.key.as_str() {
        "b" => !mods.control && !mods.platform,
        "k" => mods.control != mods.platform,
        _ => false,
    }
}

impl Switcher {
    pub(super) fn fail_loading(&mut self, error: String) {
        if matches!(self.list, List::Loading) {
            self.list = List::Failed(error);
        }
    }

    fn refilter(&mut self, active: Option<&str>) {
        self.matches.clear();
        self.cursor = 0;
        if let List::Ready(boards) = &self.list {
            let filter = self.filter.to_lowercase();
            for (index, board) in boards.iter().enumerate() {
                if filter.is_empty()
                    || board.title.to_lowercase().contains(&filter)
                    || board.id.to_lowercase().contains(&filter)
                {
                    if active == Some(board.id.as_str()) {
                        self.cursor = self.matches.len();
                    }
                    self.matches.push(index);
                }
            }
            if !self.matches.is_empty() {
                self.scroll.scroll_to_item(self.cursor);
            }
        }
    }

    fn board(&self, row: usize) -> Option<&OpenBoard> {
        let List::Ready(boards) = &self.list else {
            return None;
        };
        self.matches.get(row).map(|&index| &boards[index])
    }

    fn step(&mut self, previous: bool) {
        let count = self.matches.len();
        if count != 0 {
            self.cursor = (self.cursor + if previous { count - 1 } else { 1 }) % count;
            self.scroll.scroll_to_item(self.cursor);
        }
    }

    pub(super) fn render(&self, active: Option<&str>, cx: &Context<Viewer>) -> Div {
        let title = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("Switch boards"),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child("Esc to dismiss"),
            );
        let filter = div()
            .h(px(32.))
            .flex_none()
            .px_2()
            .flex()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(FOCUS_RING))
            .bg(rgb(TILE))
            .text_size(px(13.))
            .child(
                div()
                    .truncate()
                    .text_color(rgb(if self.filter.is_empty() { MUTED } else { INK }))
                    .child(if self.filter.is_empty() {
                        "Filter by title or ID".into()
                    } else {
                        self.filter.clone()
                    }),
            );
        let no_rows = |text: String| {
            div()
                .p_2()
                .text_size(px(13.))
                .text_color(rgb(MUTED))
                .child(text)
        };
        let rows = match &self.list {
            List::Loading => vec![no_rows("Listing boards…".into())],
            List::Failed(error) => vec![no_rows(format!("Could not list boards: {error}"))],
            List::Ready(boards) if boards.is_empty() => vec![no_rows("No open boards".into())],
            List::Ready(_) if self.matches.is_empty() => vec![no_rows("No matching boards".into())],
            List::Ready(boards) => self
                .matches
                .iter()
                .enumerate()
                .map(|(row, &index)| {
                    let board = &boards[index];
                    let current = active == Some(board.id.as_str());
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .h(px(42.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(rgb(if row == self.cursor {
                            FOCUS_RING
                        } else {
                            HAIRLINE
                        }))
                        .bg(rgb(if row == self.cursor { HIGHLIGHT } else { TILE }))
                        .hover(|row| row.bg(rgb(HIGHLIGHT)))
                        .cursor_pointer()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(13.))
                                        .child(short_line(&board.title)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.))
                                        .text_color(rgb(MUTED))
                                        .child(short_line(&board.id)),
                                ),
                        )
                        .children(board.objects.map(|count| {
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(rgb(MUTED))
                                .child(format!("{count} objects"))
                        }))
                        .children(
                            current.then(|| div().flex_none().text_size(px(11.)).child("Active")),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |viewer, event: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if event.click_count == 1 {
                                    viewer.choose_board(row, cx);
                                    // The second press may now hit the canvas instead of the row.
                                    viewer.switcher_click = viewer.switcher.is_none();
                                }
                            }),
                        )
                })
                .collect::<Vec<_>>(),
        };
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .px_3()
            .pt(px(56.))
            .pb_3()
            .bg(rgba(0x00000088))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if event.click_count == 1 {
                        viewer.switcher = None;
                        viewer.switcher_click = true;
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .w_full()
                    .max_w(px(480.))
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(rgb(HAIRLINE))
                    .bg(rgb(PANEL))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(title)
                    .child(filter)
                    .child(
                        div()
                            .id("open-boards")
                            .min_h_0()
                            .max_h(px(336.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .children(rows),
                    ),
            )
    }
}

impl Viewer {
    pub(super) fn active_board(&self) -> Option<&str> {
        match &self.target {
            BoardTarget::Discover => None,
            BoardTarget::Explicit(id) => Some(id),
            BoardTarget::Listed(board) => Some(&board.id),
        }
    }

    pub(super) fn board_title(&self) -> &str {
        if let BoardTarget::Listed(board) = &self.target {
            return &board.title;
        }
        self.scene
            .as_ref()
            .map(|scene| {
                Path::new(&scene.root)
                    .file_name()
                    .and_then(|part| part.to_str())
                    .unwrap_or(&scene.board)
            })
            .or_else(|| self.active_board())
            .unwrap_or("Boards")
    }

    pub(super) fn board_pill(&self, cx: &Context<Self>) -> Div {
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .max_w(px(140.))
            .h(px(19.))
            .px_2()
            .rounded(px(9.))
            .bg(rgb(RAISED))
            .hover(|pill| pill.bg(rgb(HIGHLIGHT)))
            .cursor_pointer()
            .text_size(px(11.))
            .text_color(rgb(INK))
            .child(div().truncate().child(short_line(self.board_title())))
            .child(div().flex_none().text_color(rgb(MUTED)).child("⌄"))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count == 1 {
                        viewer.open_switcher(window, cx);
                    }
                }),
            )
    }

    pub(super) fn open_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.is_none()
            || matches!(self.availability, Availability::Switching)
            || self.switcher.is_some()
        {
            return;
        }
        if self.host.is_none() {
            self.connect(window, cx);
        }
        let Some(host) = self.host.clone() else {
            return;
        };
        // A click can reach the pill from the composer. It releases the keys but does not send.
        self.answering.release();
        self.keyboard.focus(window, cx);
        self.space_down = false;
        self.drag = None;
        self.zoom_scroll = 0.;
        self.switcher_click = false;
        self.switcher = Some(Switcher {
            list: List::Loading,
            filter: String::new(),
            matches: Vec::new(),
            cursor: 0,
            scroll: ScrollHandle::new(),
            _load: cx.spawn(async move |this, cx| {
                let listed = host.list().await;
                let _ = this.update(cx, |viewer, cx| {
                    let active = viewer.active_board().map(str::to_owned);
                    if let Some(switcher) = &mut viewer.switcher
                        && matches!(switcher.list, List::Loading)
                    {
                        switcher.list = match listed {
                            Ok(boards) => List::Ready(boards),
                            Err(error) => List::Failed(error.to_string()),
                        };
                        switcher.refilter(active.as_deref());
                        cx.notify();
                    }
                });
            }),
        });
        cx.notify();
    }

    pub(super) fn switcher_key(&mut self, stroke: &Keystroke, held: bool, cx: &mut Context<Self>) {
        let Some(switcher) = &mut self.switcher else {
            return;
        };
        let mods = stroke.modifiers;
        let key = stroke.key.as_str();
        if mods.control && !mods.platform && !mods.alt && !mods.shift {
            match key {
                "p" => switcher.step(true),
                "n" => switcher.step(false),
                _ => return,
            }
        } else if !mods.control && !mods.platform {
            match key {
                "up" | "down" if !mods.alt && !mods.shift => switcher.step(key == "up"),
                "k" | "j" if switcher.filter.is_empty() && !mods.alt && !mods.shift => {
                    switcher.step(key == "k")
                }
                "escape" if !mods.alt && !mods.shift => self.switcher = None,
                "enter" if !mods.alt && !mods.shift => {
                    let row = switcher.cursor;
                    if !held {
                        self.choose_board(row, cx);
                    }
                    return;
                }
                "backspace" if !mods.alt => {
                    switcher.filter.pop();
                    switcher.refilter(None);
                }
                _ => {
                    if let Some(text) = stroke
                        .key_char
                        .as_deref()
                        .filter(|text| !text.chars().any(char::is_control))
                    {
                        switcher.filter.push_str(text);
                        switcher.refilter(None);
                    }
                }
            }
        }
        cx.notify();
    }

    fn choose_board(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(board) = self
            .switcher
            .as_ref()
            .and_then(|switcher| switcher.board(row))
        else {
            return;
        };
        if self.active_board() == Some(board.id.as_str()) {
            self.switcher = None;
            cx.notify();
            return;
        }
        let board = board.clone();
        let Some(answers) = self
            .host
            .as_ref()
            .and_then(|host| host.switch(board.clone()).ok())
        else {
            self.switcher.as_mut().unwrap().list =
                List::Failed("Disconnected from the host. Press Esc, then R to retry.".into());
            cx.notify();
            return;
        };
        if let Some(scene) = self.scene.take() {
            self.cameras.insert(scene.board, self.camera);
        }
        self.selection = None;
        self.set_drawer(false);
        if let Some(session) = self.answering.leave_board() {
            crate::clipboard::abandon(session);
        }
        self.answers = Some(answers);
        self.target = BoardTarget::Listed(board);
        self.availability = Availability::Switching;
        self.switcher = None;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_switcher_shortcuts_open_it() {
        for key in ["b", "ctrl-k", "cmd-k"] {
            assert!(opens(&Keystroke::parse(key).unwrap()), "{key}");
        }
        for key in ["k", "ctrl-b", "alt-k", "ctrl-shift-k", "cmd-ctrl-k"] {
            assert!(!opens(&Keystroke::parse(key).unwrap()), "{key}");
        }
    }

    #[test]
    fn matches_title_and_id_and_moves_within_filtered_rows() {
        let mut switcher = Switcher {
            list: List::Ready(vec![
                OpenBoard {
                    id: "brd_blue".into(),
                    title: "Notes".into(),
                    objects: None,
                },
                OpenBoard {
                    id: "brd_red".into(),
                    title: "Blue edits".into(),
                    objects: Some(3),
                },
                OpenBoard {
                    id: "brd_green".into(),
                    title: "Green".into(),
                    objects: None,
                },
            ]),
            filter: "BLUE".into(),
            matches: Vec::new(),
            cursor: 0,
            scroll: ScrollHandle::new(),
            _load: Task::ready(()),
        };
        switcher.refilter(Some("brd_red"));
        assert_eq!(switcher.board(switcher.cursor).unwrap().id, "brd_red");
        switcher.step(false);
        assert_eq!(switcher.board(switcher.cursor).unwrap().id, "brd_blue");
        switcher.step(true);
        assert_eq!(switcher.board(switcher.cursor).unwrap().id, "brd_red");
        switcher.filter.push('!');
        switcher.refilter(None);
        switcher.step(false);
        assert!(switcher.board(switcher.cursor).is_none());
    }
}
