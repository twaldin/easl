//! Closing tiles, as Ctrl+W, Delete and a title's cross do: at once, and undone at once, except
//! that a terminal ends what runs in it, so it asks first and names that.

use super::{Viewer, drawing_toolbar::Tip, icons, nav_history, shortcuts_config::Action, tile_zoom::ZoomControl, walkthrough};
use crate::palette::{HIGHLIGHT, MUTED, rgb};
use crate::sessions::{self, Session};
use easl_desktop::{BoardObject, Frame, Kind};
use gpui::{AnyElement, Context, MouseButton, MouseDownEvent, SharedString, Window, div, prelude::*, px};

/// How wide the cross in a title bar is, at 100%.
pub(super) const CROSS: f32 = 20.;

/// What a close leaves behind, for what comes next.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Closed {
    /// Where the tiles were, if the nearest one left is selected after them.
    pub(super) next_to: Option<Frame>,
    /// A terminal or a page among them had the keys, which the next one gets.
    pub(super) typing: bool,
}

/// A tile's zoom control with the cross right of it.
pub(super) fn beside_cross(control: Option<ZoomControl>, cross: AnyElement, scale: f32) -> ZoomControl {
    ZoomControl {
        width: control.as_ref().map_or(px(0.), |control| control.width + px(4.)) + px(CROSS),
        element: div().flex_none().flex().items_center().gap(px(4. * scale))
            .children(control.map(|control| control.element)).child(cross).into_any_element(),
    }
}

impl Viewer {
    /// The cross at the right end of a title bar while the pointer is in that. Beside other
    /// `controls` its place stays free, so that none of them moves under the pointer.
    pub(super) fn cross(
        &self, object: &BoardObject, frame: Frame, zoom: f64, controls: bool, cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let terminal = object.kind == Kind::Terminal;
        let (id, scale, size) = (object.id.clone(), zoom as f32, self.chrome_text().px(11.));
        let side = px(CROSS * scale);
        let hovered = self.hovered_title.as_deref() == Some(&object.id);
        if self.edit_scene().is_none() || !terminal && !hovered {
            return controls.then(|| div().size(side).into_any_element());
        }
        if !controls && frame.w / zoom < 110. {
            return None;
        }
        let tip = SharedString::from(match self.shortcuts.display(Action::CloseTile) {
            Some(keys) => format!("Close   {keys}"),
            None => "Close".to_owned(),
        });
        Some(div().id(SharedString::from(format!("close:{id}")))
            .size(side).flex_none().flex().items_center().justify_center().rounded(px(4. * scale)).cursor_pointer()
            .when(terminal, |cross| cross.invisible().group_hover("title-bar", |cross| cross.visible()))
            .hover(|cross| cross.bg(rgb(HIGHLIGHT)))
            .child(icons::CLOSE.draw(side * 0.7, MUTED))
            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                if viewer.chrome_press(&id, event) {
                    cx.stop_propagation();
                    if event.click_count == 1 {
                        viewer.leave_tile(window, cx);
                        viewer.selection.select(&id);
                        viewer.close_tiles(false, window, cx);
                    }
                    cx.notify();
                }
            }))
            .tooltip(move |_, cx| cx.new(|_| Tip(tip.clone(), size)).into())
            .into_any_element())
    }

    /// Closes the selected tiles. With `next`, the nearest tile left is selected, so that the same
    /// key closes that.
    pub(super) fn close_tiles(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.edits.busy() {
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
                // An agent on another machine is known by what it reports.
                agents.push(object.agent_report.as_ref().filter(|_| object.runs_agent())
                    .map(|report| Session { program: Some(report.kind.to_string()), background: Vec::new() }));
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

    fn send_close(&mut self, ids: Vec<String>, after: Closed) {
        if self.edits.busy() {
            self.edits.notice = Some("Another edit is still saving.".into());
        } else if let Some(scene) = &self.scene
            && let Some(edit) = self.edits.close(scene, ids, after)
        {
            self.send_edit(edit);
        }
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
