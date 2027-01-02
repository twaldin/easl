//! The menu of the machine that the window is on: how the link to it does, its boards, and the other
//! machines.

use super::connect::HostKey;
use super::menu::{Line, Rows};
use super::shortcuts_config::Action;
use super::{Availability, READ_ONLY, Viewer, icons, short_line};
use crate::clipboard;
use crate::palette::{DONE, ERROR, HIGHLIGHT, INK, MUTED, STALE, rgb};
use super::style::control;
use easl_desktop::{CodeHost, OpenBoard};
use gpui::{Context, Div, MouseButton, MouseDownEvent, Stateful, Task, Window, div, prelude::*, px};
use std::time::Duration;

/// More boards than this are in the list that All Boards opens.
const BOARDS: usize = 8;

fn board_detail<'a>(board: &'a OpenBoard, shown: impl Iterator<Item = &'a OpenBoard> + Clone) -> Option<&'a str> {
    let others = shown.filter(|other| other.id != board.id && other.title == board.title);
    others.clone().next()?;

    // These paths belong to the host, not necessarily the client's OS.
    const SEP: [char; 2] = ['/', '\\'];
    let root = board.root.as_deref().unwrap_or_default().trim_end_matches(SEP);
    if root.is_empty() {
        return Some(&board.id);
    }
    let mut suffixes = root.rmatch_indices(SEP).skip(1).map(|(at, _)| &root[at + 1..]);
    let shortest = suffixes.find(|suffix| {
        others.clone().all(|other| {
            !other.root.as_deref().is_some_and(|path| {
                path.trim_end_matches(SEP).strip_suffix(*suffix)
                    .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with(SEP))
            })
        })
    });
    Some(shortest.unwrap_or(root))
}

/// The boards of the machine, as it listed them last.
#[derive(Default)]
pub(super) struct Boards {
    link: u64,
    list: Vec<OpenBoard>,
    asks: Option<Task<()>>,
    /// The machine that was asked for its name.
    named: Option<HostKey>,
}

impl Viewer {
    /// Whether a host here that takes no edits is the Mac app before this one: an easld here is this
    /// app's own.
    pub(super) fn on_mac_app(&self) -> bool {
        cfg!(target_os = "macos") && matches!(self.connection.host, Some(HostKey::Local { .. }))
    }

    /// How the link to the machine does, in words and in a color.
    fn link_state(&self) -> (&'static str, u32) {
        if self.board_tabs.reconnecting() {
            return ("Reconnecting…", STALE);
        }
        match &self.availability {
            Availability::Connecting if self.scene.is_some() => ("Reconnecting…", STALE),
            Availability::Connecting => ("Connecting…", STALE),
            Availability::Disconnected(_) => ("Not connected", ERROR),
            Availability::Unlinked | Availability::Captured | Availability::Failed(_) => ("Not connected", MUTED),
            live if live.badge(self.scene.as_ref()).0 == READ_ONLY => {
                (if self.on_mac_app() { "Connected, read only while easl.app runs" } else { "Connected, read only: update easl there" }, STALE)
            }
            _ => ("Connected", DONE),
        }
    }

    fn host_rows(&self) -> Rows {
        let mut rows = Rows::default();
        let host = self.connection.host.clone();
        let (state, color) = self.link_state();
        let address = host.as_ref().and_then(HostKey::address).filter(|address| *address != self.connection.title());
        rows.lines.push(Line::Head {
            icon: icons::HOST,
            name: short_line(self.connection.title()).into(),
            state: address.map_or_else(|| state.into(), |address| format!("{state} · {}", short_line(address)).into()),
            color,
        });
        rows.rule();

        let linked = self.host.is_some();
        let shown = self.active_board();
        let link = self.live.as_ref().map(|live| live.link());
        rows.title("Boards");
        let listed = if self.boards.link == self.link { &self.boards.list[..] } else { &[] };
        let open = self.board_tabs.work().filter(|tab| Some(tab.key.link()) == link && !listed.iter().any(|board| board.id == tab.key.board()));
        let open: Vec<_> = open.map(|tab| OpenBoard { id: tab.key.board().into(), title: tab.title.into(), root: None, objects: None }).collect();
        let menu_boards = listed.iter().chain(&open).take(BOARDS);
        for board in menu_boards.clone() {
            let on = shown == Some(board.id.as_str());
            let detail = board_detail(board, menu_boards.clone()).map(short_line);
            let board = board.clone();
            let row = rows.call(short_line(&board.title), move |viewer, window, cx| {
                let link = viewer.live.as_ref().map(|live| live.link().clone());
                if link.is_some_and(|link| !viewer.activate_board(&link, Some(&board.id), window, cx)) {
                    viewer.select_board(board.clone(), cx);
                }
            }).check(on).only(linked || on);
            if let Some(detail) = detail {
                row.says(detail);
            }
        }
        let more = listed.len() + open.len() > BOARDS;
        let all = rows.run(Action::OpenBoard).only(linked);
        if more {
            all.label = "All Boards…".into();
        }
        if self.connection.local() {
            rows.run(Action::NewBoard);
        }

        rows.rule();
        rows.title("Machines");
        // The one that shows is in its place among them, also before the file knows it.
        if host.is_some() && self.connection.machines.iter().all(|row| Some(&row.host) != host.as_ref()) {
            rows.call(short_line(self.connection.title()), |_, _, _| {}).check(true);
        }
        for row in &self.connection.machines {
            let on = host.as_ref() == Some(&row.host);
            let to = row.host.clone();
            let item = rows.call(short_line(row.title()), move |viewer, window, cx| {
                if !on {
                    viewer.go_to_machine(&to, window, cx);
                }
            }).check(on);
            if let Some(address) = row.host.address().filter(|address| *address != row.title()) {
                // `mia@workshop` of `workshop` says only who.
                let user = address.strip_suffix(row.title()).and_then(|user| user.strip_suffix('@'));
                item.says(short_line(user.unwrap_or(address)));
            }
        }
        let add = rows.call("Add Machine…", Self::add_machine);
        add.key = self.shortcuts.display(Action::OpenRemote).map(Into::into);

        rows.rule();
        if (self.late || !matches!(self.availability, Availability::Live | Availability::EmptyHost | Availability::Switching)) && self.live.is_some() {
            rows.call("Reconnect", |viewer, window, cx| viewer.connect(window, cx)).key = Some("R".into());
        }
        if let Some(host) = host {
            if let Some(address) = host.address().map(str::to_owned) {
                rows.call("Copy Address", move |_, _, cx| clipboard::write(cx, address.clone()).detach());
            }
            if !matches!(host, HostKey::Local { .. }) {
                let edited = host.clone();
                rows.call("Connection Settings…", move |viewer, window, cx| viewer.edit_machine(&edited, window, cx));
            }
        }
        let others = self.connection.machines.iter().filter(|row| self.connection.host.as_ref() != Some(&row.host));
        let mut forget = Rows::default();
        for row in others {
            let host = row.host.clone();
            forget.call(short_line(row.title()), move |viewer, _, _| viewer.connection.forget(host.clone()));
        }
        if !forget.lines.is_empty() {
            rows.more("Forget Machine", forget);
        }
        rows
    }

    pub(super) fn toggle_host_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_boards(cx);
        self.toggle_menu(Self::host_rows, |buttons| &buttons.host, true, window, cx);
        if let Some(menu) = &mut self.menu {
            menu.renew = Some(Self::host_rows);
        }
    }

    /// Asks for what the menu lists: the machines of the file, and the boards of the one that shows.
    fn ask_boards(&mut self, cx: &mut Context<Self>) {
        self.ask_machines(cx);
        let Some(host) = self.host.clone() else { return };
        let link = self.link;
        self.boards.asks = Some(cx.spawn(async move |this, cx| {
            let Ok(list) = host.list().await else { return };
            let _ = this.update(cx, |viewer, cx| {
                if viewer.link == link {
                    (viewer.boards.link, viewer.boards.list) = (link, list);
                    cx.notify();
                }
            });
        }));
    }

    /// Reads which machines were used last, and what the one that shows calls itself if its address does not say.
    pub(super) fn ask_machines(&mut self, cx: &mut Context<Self>) {
        let Some(machines) = self.connection.ask_machines() else { return };
        cx.spawn(async move |this, cx| {
            let Ok(machines) = machines.recv().await else { return };
            let _ = this.update(cx, |viewer, cx| {
                if viewer.connection.machines != machines {
                    viewer.connection.machines = machines;
                    cx.notify();
                }
                viewer.ask_name(cx);
            });
        }).detach();
    }

    fn ask_name(&mut self, cx: &mut Context<Self>) {
        let host = self.connection.host.clone();
        if !self.connection.nameless() || self.boards.named == host {
            return;
        }
        let Some(machine) = self.live.as_ref().and_then(|live| CodeHost::of(live.link())) else { return };
        self.boards.named.clone_from(&host);
        cx.spawn(async move |this, cx| {
            let said = machine.run("ask a machine for its name", "uname -n", &[], &[], 256, Duration::from_secs(10)).await;
            let name = said.ok().and_then(|said| String::from_utf8(said).ok()).unwrap_or_default();
            // `machine.local` on a Mac.
            let name = name.trim().trim_end_matches(".local");
            if name.is_empty() || name.contains(char::is_whitespace) {
                return;
            }
            let _ = this.update(cx, |viewer, cx| {
                if let Some(host) = &host {
                    viewer.connection.call(host, name.to_owned());
                    cx.notify();
                }
            });
        }).detach();
    }

    /// The button of the menu, by the name of the machine. Its dot shows only when something is wrong.
    pub(super) fn host_pill(&self, cx: &Context<Self>) -> Stateful<Div> {
        let chrome = self.chrome_text();
        let (_, color) = self.link_state();
        self.bar_tip(div().id("machine"), "Machine", None)
            .relative().flex_none().max_w(chrome.px(180.)).h(chrome.px(24.)).px_2().rounded(control())
            .flex().gap(px(6.)).items_center().cursor_pointer()
            .hover(|pill| pill.bg(rgb(HIGHLIGHT)).text_color(rgb(INK)))
            .text_size(chrome.px(13.)).text_color(rgb(MUTED))
            .when(self.menu_is_from(&self.buttons.host), |pill| pill.bg(rgb(HIGHLIGHT)).text_color(rgb(INK)))
            .child(self.buttons.host.follow())
            .child(icons::HOST.draw(chrome.px(16.), MUTED))
            .child(div().min_w_0().truncate().child(short_line(self.connection.title())))
            .when(color != DONE, |pill| pill.child(div().flex_none().size(px(6.)).rounded_full().bg(rgb(color))))
            .on_mouse_down(MouseButton::Left, cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                viewer.toggle_host_menu(window, cx);
            }))
    }

    /// Lists again what an open menu shows of the link, the boards and the machines. In the others only what can run
    /// and what is on change.
    pub(super) fn renew_menu(&mut self, window: &Window) {
        let Some(renew) = self.menu.as_ref().and_then(|menu| menu.renew) else { return self.renew_items(window) };
        let mut rows = renew(self);
        rows.end();
        self.measure(&mut rows, false, window);
        if let Some(menu) = &mut self.menu {
            menu.replace(rows);
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use super::super::{app_menu::Asked, menu::{Anchor, Menu}};

    #[test]
    fn the_machine_menu_distinguishes_boards_with_the_same_title() {
        super::super::tests::with_keyboard_board(serde_json::json!([]), |cx, handle| {
            handle.update(cx, |viewer, _, _| {
                let board = |id: &str, title: &str, root: Option<&str>| OpenBoard {
                    id: id.into(), title: title.into(), root: root.map(str::to_owned), objects: None,
                };
                viewer.boards.link = viewer.link;
                viewer.boards.list = vec![
                    board("brd_easl", "main", Some("/old/easl/main")),
                    board("brd_sky", "main", Some("/old/sky/main")),
                    board("brd_agents", "agents", Some("/home/tim/agents")),
                    board("brd_other_easl", "main", Some("/new/easl/main/")),
                    board("brd_win", "main", Some(r"C:\terms\main")),
                    board("brd_unknown", "main", None),
                ];
                let rows = viewer.host_rows();
                let labels: Vec<_> = rows.items().take(6)
                    .map(|item| (item.label.as_ref(), item.detail.as_deref()))
                    .collect();
                assert_eq!(labels, [
                    ("main", Some("old/easl/main")),
                    ("main", Some("sky/main")),
                    ("agents", None),
                    ("main", Some("new/easl/main")),
                    ("main", Some(r"terms\main")),
                    ("main", Some("brd_unknown")),
                ]);
            }).unwrap();
        });
    }

    #[test]
    fn the_machine_menu_keeps_its_cursor_as_boards_come_in_and_adds_a_machine() {
        super::super::tests::with_keyboard_board(serde_json::json!([]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.connection.enabled = true;
                let mut menu = Menu::new(viewer.host_rows(), Anchor::Above(Default::default(), true), Asked::Menu);
                menu.renew = Some(Viewer::host_rows);
                viewer.show_menu(menu, window, cx);
                let press = |viewer: &mut Viewer, keys: &'static str, window: &mut Window, cx: &mut Context<Viewer>| {
                    for key in keys.split(' ') {
                        viewer.menu_key(&gpui::Keystroke::parse(key).unwrap(), false, window, cx);
                    }
                };
                press(viewer, "a d d", window, cx);
                let board = |id: &str| OpenBoard { id: id.into(), title: id.into(), root: None, objects: None };
                (viewer.boards.link, viewer.boards.list) = (viewer.link, vec![board("one"), board("two")]);
                viewer.renew_menu(window);
                let labels: Vec<_> = viewer.host_rows().items().map(|item| item.label.to_string()).collect();
                assert!(labels.iter().any(|label| label == "two"), "{labels:?}");
                press(viewer, "enter", window, cx);
                assert!(viewer.menu.is_none() && viewer.connection.sheet.is_some());
            }).unwrap();
        });
    }
}
