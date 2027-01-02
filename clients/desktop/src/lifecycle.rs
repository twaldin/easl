use super::{Availability, ChromeTextSize, LIST_ROW, Viewer, chrome_heading, connect::button, field, icons, list_row, modal, short_line};
use super::shortcuts_config;
use crate::clipboard;
use crate::palette::{ERROR, MUTED, rgb};
use crate::text_input::{Composition, TextInput};
use easl_desktop::TransportError;
use gpui::{
    Context, Div, Keystroke, MouseButton, MouseDownEvent, PathPromptOptions, ScrollHandle, Window,
    div, prelude::*, px, };
use std::{collections::VecDeque, env, fs, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    New,
    Open,
    Close,
}

fn click(
    label: &'static str,
    primary: bool,
    chrome: ChromeTextSize,
    cx: &Context<Viewer>,
    run: impl Fn(&mut Viewer, &mut Window, &mut Context<Viewer>) + 'static,
) -> Div {
    button(label, false, primary).h(chrome.px(32.)).text_size(chrome.px(13.)).on_mouse_down(
        MouseButton::Left,
        cx.listener(move |viewer, e: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            if e.click_count == 1 {
                viewer.overlay_click = true;
                run(viewer, window, cx);
            }
        }),
    )
}

pub(super) fn actions(close: bool, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
    let action = |label, action| {
        click(
            label,
            false,
            chrome,
            cx,
            move |viewer, window, cx| {
                viewer.board_action(action, window, cx);
            },
        )
    };
    div()
        .flex()
        .flex_wrap()
        .gap_2()
        .child(action("New Board…", Action::New))
        .child(action("Open Board…", Action::Open))
        .children(close.then(|| action("Close Board", Action::Close)))
}

pub(super) enum Folder {
    New,
    Open(Vec<String>),
}

impl Folder {
    pub(super) fn root(&self, input: &str, row: usize) -> Option<String> {
        match self {
            Self::Open(roots) if input.is_empty() => roots.get(row).cloned(),
            _ if input.trim().is_empty() => None,
            _ => Some(input.to_owned()),
        }
    }

    pub(super) fn render(
        &self,
        input: &TextInput,
        composition: &Composition,
        cursor: usize,
        scroll: &ScrollHandle,
        chrome: ChromeTextSize,
        cx: &Context<Viewer>,
    ) -> Div {
        let (title, placeholder, submit) = match self {
            Self::New => ("New Board", "Name, or path of a new folder", "Create"),
            Self::Open(_) => ("Open Board", "Path of a folder", "Open"),
        };
        let mut panel = div()
            .max_w(chrome.px(500.))
            .text_size(chrome.px(15.))
            .child(chrome_heading(title, chrome))
            .child(field(input, composition.composing(), placeholder, chrome, cx));
        if let Self::Open(roots) = self
            && !roots.is_empty()
            && input.text().is_empty()
        {
            let rows = roots.iter().enumerate().map(|(i, root)| {
                let folder = Path::new(root).file_name().and_then(|name| name.to_str()).unwrap_or(root);
                list_row(i == cursor)
                    .h(chrome.px(LIST_ROW))
                    .child(icons::FOLDER.draw(chrome.px(16.), MUTED))
                    .child(div().min_w_0().flex_1()
                        .child(div().truncate().text_size(chrome.px(13.)).child(short_line(folder)))
                        .child(div().truncate().text_size(chrome.px(11.)).text_color(rgb(MUTED)).child(short_line(root))))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |viewer, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if event.click_count == 1 {
                                viewer.submit_folder(Some(i), cx);
                            }
                        }),
                    )
            });
            panel = panel.child(div().pt_1().text_size(chrome.px(12.)).text_color(rgb(MUTED)).child("Recent")).child(
                div()
                    .id("recent-boards")
                    .min_h_0()
                    .max_h(px(260.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .overflow_y_scroll()
                    .track_scroll(scroll)
                    .children(rows),
            );
        }
        let buttons = div()
            .flex_none()
            .flex()
            .justify_end()
            .gap_2()
            .children(
                matches!(self, Self::Open(_))
                    .then(|| click("Browse…", false, chrome, cx, Viewer::pick_folder)),
            )
            .child(click(submit, true, chrome, cx, |viewer, _, cx| {
                viewer.submit_folder(None, cx);
            }));
        modal(panel.child(buttons), 56., cx, |viewer| {
            viewer.switcher = None
        })
    }
}

fn detail_line(text: &'static str, chrome: ChromeTextSize) -> Div {
    div().text_size(chrome.px(13.)).text_color(rgb(MUTED)).child(text)
}

// A new board gets a new directory, never an existing file or folder. Only easld writes boards.
fn create_folder(name: &str, home: Option<&Path>) -> Result<String, String> {
    let path = Path::new(name);
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        let relative = path.strip_prefix("~").unwrap_or(path);
        if relative == path && path.parent() != Some(Path::new("")) {
            return Err("Enter a name, an absolute path or a path starting with ~/.".into());
        }
        home.filter(|dir| dir.is_absolute())
            .ok_or("Enter an absolute path. Your home directory is unavailable.")?
            .join(relative)
    };
    let root = path.to_str().ok_or("Choose a UTF-8 folder path.")?;
    fs::create_dir(&path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            format!("{root} already exists. Use Open Board for an existing folder.")
        } else {
            format!("Could not create {root}: {err}")
        }
    })?;
    Ok(root.to_owned())
}

#[derive(Default)]
pub(super) struct Lifecycle(VecDeque<Dialog>);

enum Dialog {
    Pending(&'static str),
    Error(&'static str, String),
    Refused { root: String, message: String },
}

fn recovery_path(message: &str) -> Option<&str> {
    message
        .lines()
        .last()?
        .strip_prefix("Recovery copy: ")
        .filter(|s| !s.is_empty())
}

fn problem(err: TransportError) -> String {
    match err {
        TransportError::Unsent => "The board or connection changed. No request was sent.".into(),
        TransportError::Unconfirmed => {
            "The host did not confirm the request. Check the board list before retrying.".into()
        }
        other => other.to_string(),
    }
}

impl Lifecycle {
    pub(super) fn showing(&self) -> bool {
        !self.0.is_empty()
    }

    pub(super) fn refused(&mut self, root: String, message: String) {
        self.0.push_back(Dialog::Refused { root, message });
    }

    /// `local`: folders of this machine can be opened on the host, so it offers to open another.
    pub(super) fn render(&self, local: bool, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Option<Div> {
        let (title, message) = match self.0.front()? {
            Dialog::Pending(title) => {
                return Some(modal(
                    div().max_w(chrome.px(380.)).text_size(chrome.px(15.)).child(*title), 80., cx, |_| {},
                ));
            }
            Dialog::Error(title, message) => (*title, message),
            Dialog::Refused { message, .. } => ("Could not read the saved board", message),
        };
        let mut panel = div()
            .max_w(chrome.px(560.))
            .text_size(chrome.px(15.))
            .child(chrome_heading(div().text_color(rgb(ERROR)).child(title), chrome))
            .child(
                div()
                    .id("board-error")
                    .min_h_0()
                    .overflow_scroll()
                    .text_size(chrome.px(13.))
                    .child(message.clone()),
            );
        let mut buttons = div().flex_none().flex().flex_wrap().justify_end().gap_2();
        if let Some(Dialog::Refused { .. }) = self.0.front() {
            panel = panel.child(detail_line(
                "The board's file was not changed. Put a backup in its place or update easl, then try again.",
                chrome,
            ));
            if recovery_path(message).is_some() {
                buttons = buttons.child(click("Copy recovery path", false, chrome, cx, |viewer, _, cx| {
                    if let Some(Dialog::Refused { message, .. }) = viewer.lifecycle.0.front()
                        && let Some(path) = recovery_path(message)
                    {
                        clipboard::write(cx, path.into()).detach();
                    }
                }));
            }
            buttons = buttons.child(click("Retry after restore", true, chrome, cx, |viewer, _, cx| {
                viewer.retry_board(cx);
            }));
        }
        if local {
            buttons = buttons.child(click("Open another…", false, chrome, cx, |viewer, window, cx| {
                viewer.lifecycle.0.clear();
                viewer.board_action(Action::Open, window, cx);
            }));
        }
        buttons = buttons
            .child(click("Dismiss", false, chrome, cx, |viewer, _, cx| {
                viewer.dismiss_board();
                cx.notify();
            }));
        Some(modal(panel.child(buttons), 80., cx, Viewer::dismiss_board))
    }
}

impl Viewer {
    pub(super) fn can_close(&self) -> bool {
        self.scene.is_some()
            && matches!(self.availability, Availability::Live)
            && !self.edits.busy()
    }

    pub(super) fn board_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.connection.local()
            || matches!(self.availability, Availability::Switching)
            || (action == Action::Close && !self.can_close())
        {
            return;
        }
        self.leave_tile(window, cx);
        self.drag = None;
        self.space_down = false;
        match action {
            Action::New => self.folder_switcher(Folder::New, cx),
            Action::Open => self.folder_switcher(Folder::Open(Vec::new()), cx),
            Action::Close => {
                let Some(scene) = &self.scene else { return };
                let scope = (self.link, scene.epoch);
                let answer = self.ask_first(
                    "Close this board on the host?",
                    "It closes in every window and app that shows it. Its terminals keep running, and it can be opened again.",
                    "Close", window, cx,
                );
                cx.spawn_in(window, async move |this, cx| {
                    if answer.recv().await.is_ok() {
                        let _ = this.update_in(cx, |viewer, window, cx| {
                            let shown = viewer.scene.as_ref().map(|scene| (viewer.link, scene.epoch));
                            if viewer.can_close() && shown == Some(scope) {
                                viewer.close_board(window, cx);
                            }
                        });
                    }
                }).detach();
            }
        }
    }

    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open Board".into()),
        });
        self.switcher = None;
        self.lifecycle
            .0
            .push_front(Dialog::Pending("Choosing a folder…"));
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = picker.await;
            let _ = this.update_in(cx, |viewer, _, cx| {
                viewer.lifecycle.0.pop_front();
                match result {
                    Ok(Ok(Some(paths))) => match paths.first().and_then(|p| p.to_str()) {
                        Some(path) => viewer.open_root(path.into(), false, cx),
                        None => viewer.board_error(
                            "Could not open board",
                            "Choose a UTF-8 directory path.".into(),
                        ),
                    },
                    Ok(Ok(None)) => viewer.folder_switcher(Folder::Open(Vec::new()), cx),
                    _ => viewer.board_error(
                        "Could not open the folder picker",
                        "Use Open another to enter a folder path instead.".into(),
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn board_error(&mut self, title: &'static str, message: String) {
        self.switcher = None;
        self.lifecycle.0.push_front(Dialog::Error(title, message));
    }

    fn dismiss_board(&mut self) {
        if !matches!(self.lifecycle.0.front(), Some(Dialog::Pending(_))) {
            self.lifecycle.0.pop_front();
        }
    }

    fn retry_board(&mut self, cx: &mut Context<Self>) {
        if matches!(self.lifecycle.0.front(), Some(Dialog::Refused { .. }))
            && let Some(Dialog::Refused { root, .. }) = self.lifecycle.0.pop_front()
        {
            self.open_root(root, false, cx);
        }
    }

    pub(super) fn lifecycle_key(
        &mut self,
        key: &Keystroke,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if held || matches!(self.lifecycle.0.front(), Some(Dialog::Pending(_))) {
            return;
        }
        if self.app_shortcut(key) == Some(shortcuts_config::Action::OpenBoardFolder) {
            self.lifecycle.0.clear();
            self.board_action(Action::Open, window, cx);
        } else if key.modifiers == Default::default() {
            match key.key.as_str() {
                "escape" => self.dismiss_board(),
                "enter" => self.retry_board(cx),
                _ => return,
            }
        }
        cx.notify();
    }

    pub(super) fn open_root(&mut self, root: String, create: bool, cx: &mut Context<Self>) {
        self.switcher = None;
        let Some(host) = self.host.clone() else {
            self.board_error("Not connected", "Press Esc, then R to reconnect.".into());
            cx.notify();
            return;
        };
        self.lifecycle
            .0
            .push_front(Dialog::Pending("Opening board…"));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let root = if create {
                smol::unblock(move || create_folder(&root, env::home_dir().as_deref())).await
            } else {
                Ok(root)
            };
            let result = match root {
                Ok(root) => host
                    .open_board(root.clone())
                    .await
                    .map_err(|err| match err {
                        TransportError::Server { code, message }
                            if code == "unavailable"
                                && (message.contains("board file ")
                                    || message.contains("\nRecovery copy")) =>
                        {
                            Dialog::Refused { root, message }
                        }
                        other => Dialog::Error("Could not open board", problem(other)),
                    }),
                Err(message) => Err(Dialog::Error("Could not create board", message)),
            };
            let _ = this.update(cx, |viewer, cx| {
                viewer.lifecycle.0.pop_front();
                match result {
                    Ok(opened) => {
                        viewer.board_tabs.visit = Some(opened.clone());
                        viewer.select_board(opened.board, cx);
                    }
                    Err(dialog) => viewer.lifecycle.0.push_front(dialog),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn close_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(host), Some(scene)) = (self.host.clone(), &self.scene) else {
            return;
        };
        let (epoch, board) = (scene.epoch, scene.board.clone());
        self.switcher = None;
        self.lifecycle
            .0
            .push_front(Dialog::Pending("Closing board…"));
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let closed = host.close_board(epoch, board).await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.lifecycle.0.pop_front();
                match closed {
                    Ok(()) => viewer.board_was_closed(window, cx),
                    Err(err) => viewer.board_error("Could not close board", problem(err)),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_uses_a_fresh_directory_and_never_replaces_a_file() {
        let home = env::temp_dir().join(format!("easl-new-{}", std::process::id()));
        fs::create_dir(&home).unwrap();
        let folder = home.join("My Board");
        assert_eq!(
            create_folder("My Board", Some(&home)).unwrap(),
            folder.to_str().unwrap()
        );
        assert!(folder.is_dir());
        assert!(create_folder("~/My Board", Some(&home)).is_err());
        let file = home.join("saved");
        fs::write(&file, b"keep").unwrap();
        assert!(create_folder(file.to_str().unwrap(), None).is_err());
        assert_eq!(fs::read(file).unwrap(), b"keep");
        assert!(create_folder("../other", Some(&home)).is_err());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn typed_folder_takes_precedence_over_a_recent_selection() {
        let open = Folder::Open(vec!["/one".into(), "/two".into()]);
        assert_eq!(open.root("", 1).as_deref(), Some("/two"));
        assert_eq!(open.root("/three", 1).as_deref(), Some("/three"));
        assert_eq!(Folder::New.root("", 0), None);
    }

    #[test]
    fn never_offer_a_recovery_path_for_a_failed_or_unreported_copy() {
        assert_eq!(
            recovery_path("bad JSON\nRecovery copy failed: permission denied"),
            None
        );
        assert_eq!(recovery_path("board file /tmp/a can't be read"), None);
        assert_eq!(
            recovery_path("format 99\nRecovery copy: /tmp/my copy"),
            Some("/tmp/my copy")
        );
    }
}
