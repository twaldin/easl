//! A tile's content zoom from its title bar and from the wheel.
use super::{
    BODY_ZOOM, CanvasHit, TILE_HEADER, Tool, Viewer, ZoomText,
    canvas_edit::{ContentZoom, Selection},
    code_tiles::Layout as CodeLayout,
    callouts::NAMED,
    drawing_toolbar::Tip,
    graph_body, icons::{self, Icon}, note_tiles::Layout as NoteLayout,
    shortcuts_config::Action,
    pixels, short_line,
    style::{control, floating},
    terminal_view::NOTCH_LINES,
    tile_frame, titled, xy,
};
use crate::palette::{HIGHLIGHT, INK, MUTED, rgb};
use easl_desktop::{BoardObject, Frame, Kind, Scene};
use gpui::{AnyElement, Context, Div, MouseButton, MouseDownEvent, Pixels, ScrollEvent, SharedString, Task, Window, div, prelude::*, px};
use std::time::Duration;

/// How wide the percents are in a title bar, and each of the signs beside them, at 100%.
pub(super) const VALUE: f32 = 38.;
pub(super) const STEP: f32 = 20.;
/// How far the wheel turns, in pixels, for content twice as large: five notches.
const DOUBLED: f64 = 240.;
/// The wheel's gesture is over once it rests this long with the keys still held.
const REST: Duration = Duration::from_millis(1500);

/// A wheel gesture that zooms what a tile holds. The board gets the zoom when the gesture is over.
pub(super) struct WheelZoom {
    id: String,
    /// What the wheel has reached, between the steps that show.
    level: f64,
    sent: bool,
    _rest: Task<()>,
}

/// `level` as it shows and is saved, in steps of 5%.
fn stepped(level: f64) -> f64 {
    (level * 20.).round() / 20.
}

/// Where the wheel takes `level`, at least once to 100% on its way past it.
fn turned(level: f64, delta: f64) -> f64 {
    let next = (level * f64::exp2(delta / DOUBLED)).clamp(0.25, 8.);
    if (level - 1.) * (next - 1.) < 0. { 1. } else { next }
}

/// The control for a tile's zoom in its title bar, and how wide it is at 100% while the pointer is
/// elsewhere.
pub(super) struct ZoomControl {
    pub(super) kept: Pixels,
    pub(super) element: AnyElement,
}

impl Viewer {
    /// The tile whose title bar the pointer is in, which shows the controls that it keeps for that.
    pub(super) fn title_under_pointer(&self, window: &Window) -> Option<&str> {
        let at = xy(window.mouse_position());
        if !window.is_window_hovered() || self.tool != Tool::Select || self.space_down || self.drag.is_some()
            || self.over_panel(at, window) || !self.viewport(window).contains(at)
            || self.dialogs().into_iter().any(|open| open)
        {
            return None;
        }
        let object = self.tile_at(self.scene.as_ref()?, at).filter(|object| object.kind != Kind::Shape)?;
        let (frame, zoom) = (self.shown_frame(object), self.camera.zoom());
        let there = if zoom < BODY_ZOOM { zoom < NAMED } else { titled(frame, zoom) && at[1] < frame.y + 1. + TILE_HEADER * zoom };
        there.then_some(&object.id)
    }

    /// Whether the pointer is in the title bar of `object`, so that it shows its controls.
    pub(super) fn on_title(&self, object: &BoardObject, zoom: f64) -> bool {
        zoom >= BODY_ZOOM && self.hovered_title.as_deref() == Some(&object.id) && self.edit_scene().is_some()
    }

    /// The name of the tile under the pointer, above it where title bars are too small to read.
    pub(super) fn far_name(&self, scene: &Scene, viewport: Frame) -> Option<Div> {
        let object = self.hovered_title.as_deref().filter(|_| self.camera.zoom() < NAMED).and_then(|id| scene.object(id))?;
        let (icon, color) = tile_frame::mark(object, self.terminals.card(&object.id).as_ref());
        let name = tile_frame::name(object, self.code.follow_title(object).or_else(|| self.terminals.name(object)));
        let (chrome, frame) = (self.chrome_text(), self.shown_frame(object));
        let height = chrome.px(24.);
        Some(floating(div()).absolute()
            .left(pixels(frame.x.max(viewport.x + 8.)))
            .top(pixels((frame.y - 4.).max(viewport.y + 8. + f64::from(f32::from(height)))) - height)
            .h(height).max_w(chrome.px(320.)).px(chrome.px(8.)).rounded(control())
            .flex().items_center().gap(chrome.px(6.)).text_size(chrome.px(12.))
            .child(icon.draw(chrome.px(13.), color))
            .child(div().min_w_0().truncate().child(short_line(&name))))
    }

    fn tile_at<'a>(&self, scene: &'a Scene, at: [f64; 2]) -> Option<&'a BoardObject> {
        let members = self.active_group(scene).map(BoardObject::members);
        Self::object_at(scene, self.camera, CanvasHit::Select { shapes: true }, self.edits.preview(), at, members)
            .filter(|object| object.kind != Kind::Group)
    }

    fn shown_frame(&self, object: &BoardObject) -> Frame {
        let frame = self.edits.preview().map_or(object.frame, |moved| moved.shown(object, object.frame));
        self.camera.screen_frame(frame)
    }

    /// Whether the title bar of `object`, `wide` at 100%, has room for a control of `width`. The title keeps
    /// as much as it needs to tell tiles apart, and a terminal has Restart too.
    fn has_room(&self, object: &BoardObject, wide: f64, width: f32) -> bool {
        let taken = if object.kind == Kind::Terminal { 150. } else { 90. };
        f64::from(f32::from(self.chrome_text().px(width + taken))) <= wide
    }

    /// The percents that the title bar of `object`, `wide` at 100%, shows while the pointer is elsewhere.
    pub(super) fn shown_zoom(&self, object: &BoardObject, wide: f64) -> Option<u32> {
        let percent = (object.level().filter(|_| object.kind != Kind::Shape)? * 100.).round() as u32;
        (percent != 100 && !self.hide_board_chrome && self.has_room(object, wide, VALUE + STEP)).then_some(percent)
    }

    /// `−  125%  +` while the pointer is in the title bar of `object`, and else what it is zoomed
    /// to, if that is not 100%. That stays in its place, so that a pointer on its way to it does not
    /// end up on the `+`. None where the bar has no room for it.
    pub(super) fn zoom_control(&self, object: &BoardObject, frame: Frame, zoom: f64, cx: &Context<Self>) -> Option<ZoomControl> {
        let level = object.level().filter(|_| object.kind != Kind::Shape)?;
        let percent = (level * 100.).round() as u32;
        let chrome = self.chrome_text();
        let (value, step) = (chrome.px(VALUE), chrome.px(STEP));
        let hovered = self.on_title(object, zoom)
            && self.has_room(object, frame.w / zoom, VALUE + STEP * 2.);
        let stays = self.shown_zoom(object, frame.w / zoom).is_some();
        if !hovered && !stays {
            return None;
        }
        let scale = zoom as f32;
        let sign = |icon: Icon| icon.draw(step * scale * 0.7, MUTED).into_any_element();
        let part = |name: &'static str, label: AnyElement, width: Pixels, tip: Action, to: ContentZoom| {
            let part = div().id(SharedString::from(format!("{name}:{}", object.id)))
                .w(width * scale).h(px(20. * scale)).flex_none().flex().items_center().justify_center()
                .rounded(px(4. * scale)).child(label);
            let id = object.id.clone();
            // A quick click comes before the frame that shows the pointer there.
            let part = part.on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &MouseDownEvent, _, cx| {
                if viewer.chrome_press(&id, event) {
                    cx.stop_propagation();
                    viewer.zoom_tile(&id, to);
                    cx.notify();
                }
            }));
            if !hovered {
                return part;
            }
            let tip = SharedString::from(match self.shortcuts.display(tip) {
                Some(keys) => format!("{}   {keys}", tip.label()),
                None => tip.label().to_owned(),
            });
            let size = chrome.px(11.);
            part.when(to.step((level * 1000.).round() as u32).is_some(), |part| {
                part.cursor_pointer().hover(|part| part.bg(rgb(HIGHLIGHT)).text_color(rgb(INK)))
            })
            .tooltip(move |_, cx| cx.new(|_| Tip(tip.clone(), size)).into())
        };
        let out = hovered.then(|| part("zoom-out", sign(icons::MINUS), step, Action::ZoomContentOut, ContentZoom::Out));
        let now = part("zoom", ZoomText::new(format!("{percent}%"), scale).into_any_element(), value, Action::ResetContentZoom, ContentZoom::To(1000));
        let more = part("zoom-in", sign(icons::PLUS), step, Action::ZoomContentIn, ContentZoom::In);
        Some(ZoomControl {
            kept: if stays { value + step } else { px(0.) },
            element: div().flex_none().flex().items_center().text_size(chrome.px(11.) * scale).text_color(rgb(MUTED))
                .children(out).child(now).child(more.when(!hovered, |more| more.invisible())).into_any_element(),
        })
    }

    /// Zooms the tile `id`, and those that are selected with it.
    fn zoom_tile(&mut self, id: &str, zoom: ContentZoom) {
        if self.selection.contains(id) {
            return self.zoom_content(zoom);
        }
        self.end_wheel_zoom();
        let mut tile = Selection::default();
        tile.select(id);
        self.edits.queue_zoom(&tile, zoom);
        self.drain_edits();
    }

    /// Whether the wheel is one that zooms a tile's content, which then does nothing else, also
    /// where there is none to zoom.
    pub(super) fn wheel_zooms_tile(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) -> bool {
        let keys = event.modifiers;
        if !keys.alt || !keys.secondary(cx) || keys.shift {
            self.end_wheel_zoom();
            return false;
        }
        self.terminals.discard_scroll(event, &self.browsers);
        let at = xy(event.position);
        let delta = xy(event.delta.pixel_delta(px(16. * NOTCH_LINES)))[1];
        if delta == 0. {
            return true;
        }
        if self.edit_scene().is_none() {
            self.edits.notice = Some("Board editing is unavailable.".into());
            cx.notify();
            return true;
        }
        let (id, level) = match &self.wheel_zoom {
            Some(zoom) if !zoom.sent => (zoom.id.clone(), zoom.level),
            last => {
                let scene = self.scene.as_ref().unwrap();
                let Some((object, level)) = self.tile_at(scene, at).and_then(|object| Some((object, object.level()?))) else {
                    return true;
                };
                let id = object.id.clone();
                if last.as_ref().is_some_and(|last| last.id != id) {
                    self.show_board_level();
                }
                (id, level)
            }
        };
        let next = turned(level, delta);
        self.show_level(&id, stepped(next), at);
        let rest = cx.background_executor().timer(REST);
        self.wheel_zoom = Some(WheelZoom {
            id, level: next, sent: false,
            _rest: cx.spawn(async move |viewer, cx| {
                rest.await;
                let _ = viewer.update(cx, |viewer, cx| {
                    viewer.end_wheel_zoom();
                    cx.notify();
                });
            }),
        });
        cx.notify();
        true
    }

    /// Shows the tile `id` at `level` ahead of the board, with what is under `at` still there.
    fn show_level(&mut self, id: &str, level: f64, at: [f64; 2]) {
        let zoom = self.camera.zoom();
        let Some(object) = self.scene.as_mut().and_then(|scene| scene.objects.iter_mut().find(|object| object.id == id)) else { return };
        let frame = |object: &BoardObject| self.camera.screen_frame(object.frame);
        let code = |object: &BoardObject| CodeLayout::new(object, frame(object), zoom);
        let before = code(object);
        object.show_level(Some(level));
        match object.kind {
            Kind::Code => {
                let Some(layouts) = before.zip(code(object)) else { return };
                self.code.rescale(id, layouts, at[1]);
            }
            Kind::Changes => self.changes.hold(id, at[1] - graph_body(frame(object), zoom).y),
            Kind::Note => {
                if let Some(layout) = NoteLayout::new(frame(object), zoom, level) {
                    self.notes.hold(id, at[1] - layout.rows.y);
                }
            }
            Kind::Question => self.questions.hold(id, at[1] - graph_body(frame(object), zoom).y),
            Kind::Shape => {
                self.board_view.take();
            }
            _ => {}
        }
    }

    /// Has the board keep the zoom that the wheel reached, as one step to undo.
    pub(super) fn end_wheel_zoom(&mut self) {
        let Some(zoom) = self.wheel_zoom.as_mut().filter(|zoom| !zoom.sent) else { return };
        zoom.sent = true;
        let mut tile = Selection::default();
        tile.select(&zoom.id);
        let level = (stepped(zoom.level) * 1000.).round() as u32;
        if self.edit_scene().is_some() {
            self.edits.queue_zoom(&tile, ContentZoom::To(level));
            self.drain_edits();
        }
    }

    /// Shows the zoom that the board has, once it has the wheel's or will not.
    pub(super) fn settle_wheel_zoom(&mut self) {
        if self.wheel_zoom.as_ref().is_some_and(|zoom| zoom.sent) && !self.edits.zooming() {
            self.show_board_level();
        }
    }

    fn show_board_level(&mut self) {
        if let Some(zoom) = self.wheel_zoom.take()
            && let Some(object) = self.scene.as_mut().and_then(|scene| scene.objects.iter_mut().find(|object| object.id == zoom.id))
        {
            object.show_level(None);
            self.board_view.take();
        }
    }

    /// Has `scene`, which the board just sent, show what the wheel has reached.
    pub(super) fn keep_wheel_zoom(&self, scene: &mut Scene) {
        if let Some(zoom) = &self.wheel_zoom
            && let Some(object) = scene.objects.iter_mut().find(|object| object.id == zoom.id)
        {
            object.show_level(Some(stepped(zoom.level)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wheel_stops_at_100_percent_and_at_the_ends() {
        assert_eq!(stepped(turned(1., 48.)), 1.15);
        assert_eq!(stepped((0..3).fold(1., |level, _| turned(level, 48.))), 1.5);
        assert_eq!(stepped((0..5).fold(1., |level, _| turned(level, 48.))), 2.);
        assert_eq!(turned(1.1, -48.), 1.);
        assert_eq!(turned(0.95, 48.), 1.);
        assert_eq!((turned(7.9, 480.), turned(0.26, -480.)), (8., 0.25));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_notch_over_a_tile_zooms_that_tile_alone() {
        use super::super::tests::with_keyboard_board;
        use gpui::{Modifiers, PlatformInput, ScrollDelta, ScrollEvent, point};

        let note = |id: &str, x| serde_json::json!({
            "id": id, "type": "note", "rev": 1, "z": 0,
            "frame": {"x": x, "y": 80, "w": 240, "h": 200}, "props": {"markdown": "a"},
        });
        with_keyboard_board(serde_json::json!([note("obj_left", 20), note("obj_right", 300)]), |cx, handle| {
            let window: gpui::AnyWindowHandle = handle.into();
            let camera = handle.update(cx, |viewer, _, _| viewer.camera.offset).unwrap();
            window.update(cx, |_, window, cx| {
                window.draw(cx).clear(cx);
                // As X11 has a notch: three lines.
                window.dispatch_event(PlatformInput::Scroll(ScrollEvent {
                    position: point(px(120.), px(200.)), delta: ScrollDelta::Lines(point(0., 3.)),
                    modifiers: Modifiers { control: true, alt: true, ..Default::default() }, ..Default::default()
                }), cx);
            }).unwrap();
            handle.update(cx, |viewer, _, _| {
                let level = |id: &str| viewer.scene.as_ref().unwrap().object(id).unwrap().level();
                assert_eq!((level("obj_left"), level("obj_right")), (Some(1.15), Some(1.)));
                assert_eq!(viewer.camera.offset, camera);
            }).unwrap();
        });
    }
}
