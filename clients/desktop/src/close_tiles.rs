//! Closing tiles, as Ctrl+W, Delete and a title's cross do: at once, and undone at once, except
//! that a terminal ends what runs in it, so it asks first and names that. So does an undo that
//! takes a terminal away.

use super::{Viewer, canvas_edit::{Drag, Pointer, Replay, TitleControl}, icons, nav_history, shortcuts_config::Action, tile_frame, walkthrough};
use crate::sessions::{self, Session};
use easl_desktop::{BoardObject, Frame, Kind};
use gpui::{App, Context, Div, MouseButton, MouseDownEvent, Stateful, Window, prelude::*};

/// What a close leaves behind, for what comes next.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Closed {
    /// Where the tiles were, if the nearest one left is selected after them.
    pub(super) next_to: Option<Frame>,
    /// A terminal or a page among them had the keys, which the next one gets.
    pub(super) typing: bool,
}

/// An agent on another machine is known by what it reports.
fn reported(terminal: &BoardObject) -> Option<Session> {
    let report = terminal.agent_report.as_ref().filter(|_| terminal.runs_agent())?;
    Some(Session { program: Some(report.kind.to_string()), background: Vec::new() })
}

impl Viewer {
    /// The cross at the right end of the title bar of `id`.
    pub(super) fn cross(&self, id: &str, scale: f32, cx: &Context<Self>) -> Stateful<Div> {
        let tip = match self.shortcuts.display(Action::CloseTile) {
            Some(keys) => format!("Close   {keys}"),
            None => "Close".to_owned(),
        };
        tile_frame::control(format!("close:{id}").into(), icons::CLOSE, tip.into(), scale, self.chrome_text().px(11.))
            .on_mouse_down(MouseButton::Left, self.title_press(id, TitleControl::Close, cx))
    }

    /// Takes a press on `control` in the title bar of `id`, which acts once it is let go there.
    pub(super) fn title_press(
        &self, id: &str, control: TitleControl, cx: &Context<Self>,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        let id = id.to_owned();
        cx.listener(move |viewer, event: &MouseDownEvent, _, cx| {
            if viewer.chrome_press(&id, event) {
                cx.stop_propagation();
                // The second press of a double click can be on the cross of the tile that was under the first.
                let again = matches!(control, TitleControl::Close) && event.click_count > 1;
                viewer.drag = (!again).then(|| Drag::Control(Pointer::new(super::xy(event.position)), id.clone(), control));
            }
        })
    }

    pub(super) fn title_control(&mut self, id: String, control: TitleControl, window: &mut Window, cx: &mut Context<Self>) {
        match control {
            TitleControl::Close => {
                self.leave_tile(window, cx);
                self.selection.select(&id);
                self.close_tiles(false, window, cx);
            }
            TitleControl::Restart => self.restart_terminal(id, window, cx),
            TitleControl::Zoom(zoom) => self.zoom_tile(&id, zoom),
        }
        cx.notify();
    }

    /// Closes the selected tiles. With `next`, the nearest tile left is selected, so that the same
    /// key closes that.
    pub(super) fn close_tiles(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        // What was typed in them is saved first, so that undo brings that back too.
        self.leave_text();
        if self.edits.texts.saving() {
            self.edits.texts.closing = Some(next);
            return;
        }
        let Some(scene) = self.edit_scene() else {
            self.edits.notice = Some("Board editing is unavailable.".into());
            return;
        };
        let (mut ids, mut terminals, mut agents, mut area) = (Vec::new(), Vec::new(), Vec::new(), None::<Frame>);
        for object in self.selection.objects(scene) {
            ids.push(object.id.clone());
            area = Some(area.map_or(object.frame, |area| walkthrough::union(area, object.frame)));
            if object.kind == Kind::Terminal {
                terminals.push(object.id.clone());
                agents.push(reported(object));
            }
        }
        let typing = self.terminals.typing().is_some() || self.browsers.typing(self.selection.single());
        let after = Closed { next_to: area.filter(|_| next), typing };
        if terminals.is_empty() {
            return self.send_close(ids, after);
        }
        let (scope, board) = ((self.link, scene.epoch), scene.board.clone());
        let title = match terminals.len() {
            1 => "Close this terminal?".to_owned(),
            count => format!("Close {count} terminals?"),
        };
        let answer = self.ask_first(title, sessions::closing(&agents), "Close", window, cx);
        let found = cx.background_executor().spawn(async move { sessions::sessions(&board, &terminals) });
        let asked = answer.clone();
        cx.spawn(async move |this, cx| {
            let found: Vec<_> = found.await.into_iter().zip(agents).map(|(found, agent)| found.or(agent)).collect();
            let _ = this.update(cx, |viewer, cx| {
                if !asked.is_closed() && let Some(confirmation) = &mut viewer.confirmation {
                    confirmation.detail = sessions::closing(&found).into();
                    cx.notify();
                }
            });
        }).detach();
        cx.spawn(async move |this, cx| {
            if answer.recv().await.is_ok() {
                let _ = this.update(cx, |viewer, cx| {
                    if viewer.edit_scene().is_some_and(|scene| (viewer.link, scene.epoch) == scope) {
                        viewer.send_close(ids, after);
                        cx.notify();
                    }
                });
            }
        }).detach();
    }

    /// An undo, or a redo, of the change made `at` that revision ends `terminals`: it goes on by itself only if
    /// nothing runs in them.
    pub(super) fn ask_to_end(&mut self, direction: Replay, at: u64, terminals: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.edit_scene() else { return };
        let agents: Vec<_> = terminals.iter().map(|id| scene.object(id).and_then(reported)).collect();
        // They need not be in view, nor be what the user meant.
        let what = match terminals.as_slice() {
            [one] => super::short_line(scene.object(one).map_or("a terminal", BoardObject::terminal_notice_name)),
            many => format!("{} terminals", many.len()),
        };
        let title = if direction == Replay::Undo { format!("Undo and close {what}?") } else { format!("Redo and close {what}?") };
        let (scope, board, tiles) = ((self.link, scene.epoch), scene.board.clone(), terminals.clone());
        let found = cx.background_executor().spawn(async move { sessions::sessions(&board, &tiles) });
        cx.spawn_in(window, async move |this, cx| {
            let found: Vec<_> = found.await.into_iter().zip(agents).map(|(found, agent)| found.or(agent)).collect();
            let still = |viewer: &Self| viewer.edit_scene().is_some_and(|scene| (viewer.link, scene.epoch) == scope);
            if found.iter().any(|session| *session != Some(Session::default())) {
                let answer = this.update_in(cx, |viewer, window, cx| {
                    still(viewer).then(|| viewer.ask_first(title, sessions::closing(&found), "Close", window, cx))
                });
                let Ok(Some(answer)) = answer else { return };
                if answer.recv().await.is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |viewer, cx| {
                if still(viewer) {
                    viewer.edits.replay_ending(direction, at, terminals);
                    viewer.drain_edits();
                    cx.notify();
                }
            });
        }).detach();
    }

    fn send_close(&mut self, ids: Vec<String>, after: Closed) {
        self.edits.queue_close(ids, after);
        self.drain_edits();
    }

    /// The tiles are gone: unless the user selected something else meanwhile, the nearest one left
    /// takes their place, with the keys if they had them.
    pub(super) fn tiles_closed(&mut self, after: &Closed, window: &Window) {
        let (Some(area), 0, Some(scene)) = (after.next_to, self.selection.len(), &self.scene) else { return };
        let members = self.active_group(scene).map(|group| group.members());
        let Some(next) = walkthrough::nearest(scene, members, area) else { return };
        let (id, frame) = (next.id.clone(), next.frame);
        self.selection.select(&id);
        self.camera = nav_history::pan_to(self.camera, frame, self.clear_of_chrome(self.viewport(window)));
        // Where Ctrl is the shell's, a terminal with the keys would take the next Ctrl+W.
        if after.typing || cfg!(target_os = "macos") {
            self.attention.focus_tile = Some(id);
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::{canvas_edit::Finished, tests::{keyboard_scene, press_viewer_key, with_keyboard_board}};
    use easl_desktop::{EditOutcome, Follower, Link};
    use serde_json::{Value, json};

    fn tile(id: &str, kind: &str, x: f64) -> Value {
        json!({"id": id, "type": kind, "rev": 1, "z": 0, "frame": {"x": x, "y": 0, "w": 200, "h": 120}, "props": {}})
    }

    #[test]
    fn the_close_key_goes_from_tile_to_tile_but_asks_before_a_terminal_ends() {
        let left = [tile("obj_near", "note", 240.), tile("obj_far", "note", 900.), tile("obj_term", "terminal", 480.)];
        let all: Vec<_> = [tile("obj_first", "note", 0.)].into_iter().chain(left.clone()).collect();
        with_keyboard_board(all.into(), move |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let mut follower = Follower::new(Link::Socket("/fixture/host.sock".into()));
                let (_updates, host, _answers, _worker) = follower.connect(viewer.target.clone());
                viewer.host = Some(host);
                viewer.selection.select("obj_first");
                press_viewer_key(viewer, window, cx, "ctrl-w");
                assert!(viewer.edits.busy() && viewer.confirmation.is_none());
                let Finished::Closed(after) = viewer.edits.finish(Ok(EditOutcome::Deleted)) else { panic!() };
                let scene = keyboard_scene("brd_keyboard", Some("open_keyboard"), Value::from(left.to_vec()));
                viewer.install(scene, viewer.viewport(window));
                viewer.tiles_closed(&after, window);
                assert_eq!(viewer.selection.single(), Some("obj_near"));

                viewer.selection.toggle("obj_term");
                for key in ["ctrl-w", "ctrl-shift-w", "delete"] {
                    press_viewer_key(viewer, window, cx, key);
                    assert!(viewer.confirmation.is_some(), "{key}");
                    press_viewer_key(viewer, window, cx, "enter");
                    assert!(viewer.confirmation.is_none() && !viewer.edits.busy(), "{key}: Enter closes nothing");
                    assert_eq!(viewer.selection.len(), 2, "{key}");
                }

                viewer.selection.clear();
                press_viewer_key(viewer, window, cx, "ctrl-w");
                assert!(viewer.confirmation.is_none() && !viewer.edits.busy());
            }).unwrap();
        });
    }
}
