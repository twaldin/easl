//! The mouse's quick ways around the board: a double click goes up to a tile and back, and the
//! middle button drags the board from anywhere, also from over a tile.

use super::{
    BODY_ZOOM, CanvasHit, TILE_HEADER, Tool, Viewer, drawing, in_group_scope,
    canvas_edit::{Handle, Pointer, resizable},
    nav_history, note_editor::holds_text, titled, xy,
};
use easl_desktop::{BoardObject, Camera, Frame, Kind};
use gpui::{Context, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Window};

/// Where a double click took the board, for the next one to take it back.
pub(super) struct CloseUp {
    id: String,
    before: Camera,
    after: Camera,
}

/// Whether `object` is a tile that steps go through.
pub(super) fn is_tile(object: &BoardObject) -> bool {
    !drawing(&object.kind) && object.kind != Kind::Group && !object.archived() && object.drawable_frame().is_some()
}

/// A press of the middle button, which is a click for what is under it unless it moves the board.
pub(super) struct MiddlePress {
    press: MouseDownEvent,
    pointer: Pointer,
    from: [f64; 2],
}

fn same(a: Camera, b: Camera) -> bool {
    a.offset == b.offset && a.zoom() == b.zoom()
}

impl Viewer {
    /// A second click on the selected object at `at`, unless it changes nothing: into a group, into
    /// the text of a drawing or a note, or up to any other tile.
    pub(super) fn double_click(&mut self, at: [f64; 2], window: &mut Window, cx: &mut Context<Self>) -> bool {
        let (Some(scene), zoom) = (&self.scene, self.camera.zoom()) else { return false };
        let members = self.active_group(scene).map(BoardObject::members);
        let hit = CanvasHit::Select { shapes: self.edit_scene().is_some() };
        let Some(object) = Self::object_at(scene, self.camera, hit, None, at, members)
            .filter(|object| self.selection.single() == Some(&object.id))
        else { return false };
        let shown = self.camera.screen_frame(object.frame);
        if resizable(object) && self.edit_scene().is_some() && Handle::at(shown, at).is_some() {
            return false;
        }
        let text = holds_text(object) && zoom >= BODY_ZOOM && titled(shown, zoom) && at[1] >= shown.y + TILE_HEADER * zoom;
        match object.kind {
            Kind::Group => self.enter_selected_group(window),
            Kind::Arrow => return false,
            Kind::Shape if holds_text(object) => self.edit_selected(window, cx),
            Kind::Shape => return false,
            Kind::Note if text => self.edit_selected(window, cx),
            _ => {
                let (id, frame) = (object.id.clone(), object.frame);
                if zoom < BODY_ZOOM && object.kind == Kind::Html {
                    self.prepare_web(&id, self.viewport(window), window, cx);
                }
                self.close_up_or_back(id, frame, window);
            }
        }
        cx.notify();
        true
    }

    fn close_up_or_back(&mut self, id: String, frame: Frame, window: &Window) {
        if let Some(CloseUp { before, .. }) = self.close_up.take()
            .filter(|last| last.id == id && same(last.after, self.camera))
        {
            self.camera = before;
            return;
        }
        let before = self.camera;
        let after = nav_history::close_up(before, frame, self.clear_of_chrome(self.viewport(window)), 1.);
        let record = self.availability.records_navigation();
        self.navigation.jump(&mut self.camera, &mut self.selection, after, &id, record);
        self.attention.focus_tile = Some(id.clone());
        self.close_up = (!same(before, after)).then_some(CloseUp { id, before, after });
    }

    /// Enter: gives the selected terminal or page the keys, and shows it if it does not.
    pub(super) fn enter_tile(&mut self, window: &Window) -> bool {
        let Some(tile) = self.scene.as_ref().zip(self.selection.single())
            .and_then(|(scene, id)| scene.object(id))
            .filter(|tile| matches!(tile.kind, Kind::Terminal | Kind::Browser))
        else { return false };
        let (id, frame, view) = (tile.id.clone(), tile.frame, self.clear_of_chrome(self.viewport(window)));
        let after = if self.camera.zoom() < BODY_ZOOM {
            nav_history::close_up(self.camera, frame, view, 1.)
        } else {
            nav_history::pan_to(self.camera, frame, view)
        };
        let record = self.availability.records_navigation();
        self.navigation.jump(&mut self.camera, &mut self.selection, after, &id, record);
        self.attention.focus_tile = Some(id);
        self.finish_attention_focus(window);
        // Enter held down runs nothing there.
        self.latch_key();
        true
    }

    /// Tab: selects the next tile in reading order, or the one before it, and gives it the keys as Enter does.
    pub(super) fn step_tile(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = &self.scene else { return };
        let members = self.active_group(scene).map(BoardObject::members);
        let mut tiles: Vec<_> = scene.on_board().filter(|object| {
            is_tile(object) && in_group_scope(members, &object.id)
        }).collect();
        tiles.sort_by(|a, b| {
            a.frame.y.total_cmp(&b.frame.y).then(a.frame.x.total_cmp(&b.frame.x)).then_with(|| a.id.cmp(&b.id))
        });
        let Some(last) = tiles.len().checked_sub(1) else { return };
        let at = self.selection.single().and_then(|id| tiles.iter().position(|tile| tile.id == id));
        let next = tiles[match (at, back) {
            (Some(at), false) if at < last => at + 1,
            (Some(at), true) if at > 0 => at - 1,
            (_, false) => 0,
            (_, true) => last,
        }];
        let (id, frame) = (next.id.clone(), next.frame);
        self.selection.select(&id);
        self.acknowledge_selection(false, cx);
        self.camera = nav_history::pan_to(self.camera, frame, self.clear_of_chrome(self.viewport(window)));
        self.tabbed = Some(id);
        if self.camera.zoom() >= BODY_ZOOM && !self.web_enter(window, cx) && !self.text_enter(window, cx) {
            self.enter_tile(window);
        }
        cx.notify();
    }

    /// Whether the middle button at `at` is for the program or the page there, which has the keys.
    fn takes_middle(&self, at: [f64; 2]) -> bool {
        let Some(scene) = &self.scene else { return false };
        let members = self.active_group(scene).map(BoardObject::members);
        Self::object_at(scene, self.camera, CanvasHit::Select { shapes: false }, None, at, members).is_some_and(|tile| {
            let title = self.camera.screen_frame(tile.frame).y + TILE_HEADER * self.camera.zoom();
            at[1] >= title && (self.browsers.typing(Some(&tile.id)) || self.terminals.reports_mouse(&tile.id))
        })
    }

    /// Holds a press of the middle button back until it is a click or moves.
    pub(super) fn middle_press(&mut self, event: &MouseDownEvent) -> bool {
        let at = xy(event.position);
        if event.button != MouseButton::Middle || self.drag.is_some() || self.takes_middle(at) {
            return false;
        }
        self.middle = Some(MiddlePress { press: event.clone(), pointer: Pointer::new(at), from: at });
        true
    }

    pub(super) fn middle_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        let Some(middle) = &mut self.middle else { return false };
        if event.pressed_button != Some(MouseButton::Middle) {
            // It came up where no window could say so.
            self.middle = None;
            return false;
        }
        let at = xy(event.position);
        if middle.pointer.motion(at) {
            self.camera.pan([at[0] - middle.from[0], at[1] - middle.from[1]]);
            middle.from = at;
            self.terminals.cancel_scroll(&self.browsers);
            self.redraw(cx);
        }
        true
    }

    /// The middle button is up: what it did not move gets the click.
    pub(super) fn middle_release(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(middle) = self.middle.take_if(|_| event.button == MouseButton::Middle) else { return false };
        if middle.pointer.clicked() {
            self.press_button(&middle.press, window, cx);
            return false;
        }
        true
    }

    /// Whether the tool in hand lets a double click act.
    pub(super) fn double_clicks(&self, event: &MouseDownEvent) -> bool {
        event.click_count == 2 && !event.modifiers.shift && !self.space_down && self.tool == Tool::Select
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::{super::tests::with_keyboard_board, *};
    use gpui::{Modifiers, point, px};
    use serde_json::json;

    #[test]
    fn a_double_click_goes_up_to_a_tile_and_back_or_into_a_group() {
        with_keyboard_board(json!([
            {"id": "obj_note", "type": "note", "rev": 1, "z": 1,
             "frame": {"x": 100, "y": 300, "w": 400, "h": 300}, "props": {}},
            {"id": "obj_group", "type": "group", "rev": 1, "z": 0,
             "frame": {"x": 60, "y": 240, "w": 500, "h": 400}, "props": {"members": ["obj_note"]}},
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.camera.zoom_to(0.5, [0.; 2]);
                let before = viewer.camera;
                viewer.selection.select("obj_note");
                let screen = |camera: Camera, x, y| {
                    let at = camera.screen_frame(Frame { x, y, w: 0., h: 0. });
                    [at.x, at.y]
                };
                let title = |viewer: &Viewer| screen(viewer.camera, 120., 310.);
                assert!(viewer.double_click(title(viewer), window, cx));
                assert_eq!(viewer.camera.zoom(), 1.);
                let shown = viewer.camera.screen_frame(Frame { x: 100., y: 300., w: 400., h: 300. });
                assert!(shown.x > 0. && shown.y > 0., "{shown:?}");
                assert!(viewer.double_click(title(viewer), window, cx));
                assert!(same(viewer.camera, before));

                // From where the user went meanwhile, it is a way up again.
                viewer.double_click(title(viewer), window, cx);
                viewer.camera.pan([30., 0.]);
                viewer.double_click(title(viewer), window, cx);
                assert_eq!(viewer.camera.zoom(), 1.);
                assert!(!same(viewer.camera, before));

                viewer.camera = before;
                viewer.selection.select("obj_group");
                assert!(viewer.double_click(screen(before, 80., 250.), window, cx));
                assert_eq!(viewer.entered_group.as_deref(), Some("obj_group"));
            }).unwrap();
        });
    }

    #[test]
    fn the_middle_button_moves_the_board_or_clicks_what_is_under_it() {
        with_keyboard_board(json!([{
            "id": "obj_term", "type": "terminal", "rev": 1, "z": 0,
            "frame": {"x": 0, "y": 0, "w": 400, "h": 300}, "props": {},
        }]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let at = |x: f32| point(px(x), px(100.));
                let press = |x| MouseDownEvent {
                    button: MouseButton::Middle, position: at(x), click_count: 1,
                    modifiers: Modifiers::default(), first_mouse: false,
                };
                let moved = |x| MouseMoveEvent {
                    position: at(x), modifiers: Modifiers::default(), pressed_button: Some(MouseButton::Middle),
                };
                let up = |x| MouseUpEvent {
                    button: MouseButton::Middle, position: at(x), click_count: 1, modifiers: Modifiers::default(),
                };
                let before = viewer.camera;
                assert!(viewer.middle_press(&press(100.)));
                assert!(viewer.middle_move(&moved(101.), cx));
                assert!(!viewer.middle_release(&up(101.), window, cx), "what is under a click hears of it");
                assert!(same(viewer.camera, before));

                assert!(viewer.middle_press(&press(100.)));
                viewer.middle_move(&moved(140.), cx);
                viewer.middle_move(&moved(160.), cx);
                assert!(viewer.middle_release(&up(160.), window, cx));
                assert_eq!(viewer.camera.offset, [before.offset[0] + 60., before.offset[1]]);
            }).unwrap();
        });
    }
}
