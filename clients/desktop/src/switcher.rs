use super::{
    Availability, Viewer, field, heading, list_row, modal, no_rows, short_line, text_input,
};
use crate::palette::{HIGHLIGHT, INK, MUTED, RAISED};
use easl_desktop::{BoardTarget, OpenBoard};
use gpui::{
    Context, Div, Keystroke, MouseButton, MouseDownEvent, ScrollHandle, Task, Window, div,
    prelude::*, px, rgb,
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

/// What a key does in the switcher beyond what it changes there.
#[derive(Debug, PartialEq, Eq)]
enum SwitcherKey {
    Changed,
    /// A key that types: the platform commits its text to [`Viewer::switcher_text`], a dead key's
    /// only once the next key composes a character with it.
    Input,
    Close,
    Choose(usize),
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

    /// What is typed.
    pub(super) fn filter(&self) -> &str {
        &self.filter
    }

    /// Types `text`, as the platform commits it, at the end of the filter.
    fn type_text(&mut self, text: &str) -> bool {
        if text.is_empty() || text.chars().any(char::is_control) {
            return false;
        }
        self.filter.push_str(text);
        self.refilter(None);
        true
    }

    /// What `stroke` does in the switcher, if it is the switcher's: it moves the cursor, or closes
    /// the switcher or chooses the cursor's row, or it types. With an empty filter, `k` and `j` move
    /// too, unless they type another character, as AltGr does on X11.
    fn key(&mut self, stroke: &Keystroke) -> Option<SwitcherKey> {
        let mods = stroke.modifiers;
        let key = stroke.key.as_str();
        if mods.control && !mods.platform && !mods.alt && !mods.shift {
            match key {
                "p" => self.step(true),
                "n" => self.step(false),
                _ => return None,
            }
        } else if !mods.control && !mods.platform {
            match key {
                "up" | "down" if !mods.alt && !mods.shift => self.step(key == "up"),
                "k" | "j"
                    if self.filter.is_empty()
                        && !mods.alt
                        && !mods.shift
                        && stroke.key_char.as_deref().is_none_or(|text| text == key) =>
                {
                    self.step(key == "k")
                }
                "escape" if !mods.alt && !mods.shift => return Some(SwitcherKey::Close),
                "enter" if !mods.alt && !mods.shift => {
                    return Some(SwitcherKey::Choose(self.cursor));
                }
                "backspace" if !mods.alt => {
                    self.filter.pop();
                    self.refilter(None);
                }
                _ => {
                    stroke
                        .key_char
                        .as_deref()
                        .filter(|text| !text.chars().any(char::is_control))?;
                    return Some(SwitcherKey::Input);
                }
            }
        } else {
            return None;
        }
        Some(SwitcherKey::Changed)
    }

    pub(super) fn render(&self, active: Option<&str>, cx: &Context<Viewer>) -> Div {
        let title = div()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child("Switch boards");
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
                    list_row(row == self.cursor)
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
                                    viewer.overlay_click = viewer.switcher.is_none();
                                }
                            }),
                        )
                })
                .collect::<Vec<_>>(),
        };
        let panel = div()
            .max_w(px(480.))
            .child(heading(title, "Esc to dismiss"))
            .child(
                field(&self.filter, "Filter by title or ID")
                    .relative()
                    .child(text_input(cx)),
            )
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
            );
        modal(panel, 56., cx, |viewer| viewer.switcher = None)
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
        self.overlay_click = false;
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
        let Some(key) = switcher
            .key(stroke)
            .filter(|key| *key != SwitcherKey::Input)
        else {
            // Not the switcher's, or text, which the platform commits to `switcher_text`.
            return;
        };
        // What the switcher takes types nothing besides.
        cx.stop_propagation();
        match key {
            SwitcherKey::Changed | SwitcherKey::Input => {}
            SwitcherKey::Close => self.switcher = None,
            SwitcherKey::Choose(row) => {
                if !held {
                    self.choose_board(row, cx);
                }
                return;
            }
        }
        cx.notify();
    }

    /// Text the platform commits while the switcher has the keys: what a key typed, AltGr's
    /// character and the one a dead key composes with the next key among them, or an input
    /// method's. Returns whether what shows changed.
    pub(super) fn switcher_text(&mut self, text: &str) -> bool {
        self.switcher
            .as_mut()
            .is_some_and(|switcher| switcher.type_text(text))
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
        self.edits.notice = None;
        // A draft never goes from one board to another.
        if self.editor.is_some() {
            self.close_editor();
        }
        self.reset_edits("Board switched");
        if let Some(scene) = self.scene.take() {
            self.cameras.insert(scene.board, self.camera);
        }
        self.selection.clear();
        // What Find lists and what the inspector shows are the board's that the viewer leaves.
        self.find = None;
        self.inspector = None;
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

    fn board(id: &str, title: &str) -> OpenBoard {
        OpenBoard {
            id: id.into(),
            title: title.into(),
            objects: None,
        }
    }

    fn listing(boards: Vec<OpenBoard>) -> Switcher {
        let mut switcher = Switcher {
            list: List::Ready(boards),
            filter: String::new(),
            matches: Vec::new(),
            cursor: 0,
            scroll: ScrollHandle::new(),
            _load: Task::ready(()),
        };
        switcher.refilter(None);
        switcher
    }

    #[test]
    fn keys_type_into_the_filter_altgr_included_and_k_moves_only_when_typed_alone() {
        let mut switcher = listing(vec![board("brd_a", "Plans"), board("brd_b", "Ĳssel ĸ")]);
        let altgr = |key: &str, text: &str| gpui::KeyDownEvent {
            keystroke: Keystroke {
                modifiers: gpui::Modifiers {
                    control: true,
                    alt: true,
                    ..Default::default()
                },
                key: key.into(),
                key_char: Some(text.into()),
            },
            is_held: false,
            prefer_character_input: true,
        };
        assert_eq!(
            switcher.key(&Keystroke::parse("j").unwrap()),
            Some(SwitcherKey::Changed)
        );
        assert_eq!(switcher.cursor, 1);
        // AltGr+K types "ĸ" on some layouts. On Windows GPUI reports a Ctrl+Alt chord, which does
        // nothing here, and as a field takes it, a key that types; on X11, a `k` that types "ĸ".
        // Neither moves, though `k` alone would.
        let event = altgr("k", "ĸ");
        assert_eq!(switcher.key(&event.keystroke), None);
        let windows = crate::answering::typed_key(&event);
        let x11 = Keystroke {
            modifiers: Default::default(),
            key: "k".into(),
            key_char: Some("ĸ".into()),
        };
        for stroke in [&*windows, &x11] {
            assert_eq!(switcher.key(stroke), Some(SwitcherKey::Input));
        }
        assert_eq!(switcher.cursor, 1);
        assert!(switcher.type_text("ĸ"));
        assert_eq!(switcher.filter, "ĸ");
        assert_eq!(switcher.board(0).unwrap().id, "brd_b");
        assert!(switcher.board(1).is_none());
        assert_eq!(
            switcher.key(&Keystroke::parse("enter").unwrap()),
            Some(SwitcherKey::Choose(0))
        );
        assert_eq!(
            switcher.key(&Keystroke::parse("escape").unwrap()),
            Some(SwitcherKey::Close)
        );
    }

    #[test]
    fn the_filter_types_what_the_platform_commits_for_altgr_and_a_dead_key() {
        for keys in crate::answering::altgr_and_dead_keys() {
            let mut switcher = listing(vec![board("brd_a", "Plans")]);
            for (event, commits) in keys {
                let key = switcher.key(&crate::answering::typed_key(&event));
                // Only a key that the switcher takes goes no further.
                if matches!(key, None | Some(SwitcherKey::Input))
                    && let Some(text) = commits
                {
                    assert!(switcher.type_text(text));
                }
            }
            assert_eq!(switcher.filter, "@€ñ");
        }
        // A control character is no text.
        let mut switcher = listing(vec![board("brd_a", "Plans")]);
        assert!(!switcher.type_text("\r"));
        assert_eq!(switcher.filter, "");
    }
}
