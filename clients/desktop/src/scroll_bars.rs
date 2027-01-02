//! The scroll bars of the tiles whose text this viewer draws itself, for the mouse to take.

use super::changes_tiles::Layout as ChangesLayout;
use super::note_tiles::Layout as NoteLayout;
use super::{CanvasHit, Handle, MUTED, Tool, Viewer, note_editor, pixels, xy};
use crate::palette::rgb;
use easl_desktop::{BoardObject, Frame, Kind};
use gpui::{Context, Div, MouseButton, MouseDownEvent, div, prelude::*};

/// How wide the part of a tile at 100% is that takes its bar.
const REACH: f64 = 10.;

/// A tile's scroll bar on screen.
pub(super) struct Bar {
    /// All that it moves in, and is taken by.
    pub(super) track: Frame,
    /// Where it is there, from the top, and how long it is.
    pub(super) thumb: [f64; 2],
    /// How far the tile scrolls from end to end, in the rows that the wheel counts.
    pub(super) rows: f64,
}

/// The bar that the mouse holds, or is over.
pub(super) struct Hand {
    id: String,
    /// How far under the top of the bar it holds it. None: it is over it.
    holds: Option<f64>,
}

impl Hand {
    pub(super) fn held(&self) -> bool {
        self.holds.is_some()
    }
}

impl Bar {
    /// Along the right of `area`, for a tile drawn at `zoom`.
    pub(super) fn right_of(area: Frame, zoom: f64, thumb: [f64; 2], rows: f64) -> Self {
        let wide = (REACH * zoom).min(area.w);
        Self { track: Frame { x: area.x + area.w - wide, w: wide, ..area }, thumb, rows }
    }

    /// How many rows to scroll for its top to be at `top` in its track.
    fn way(&self, top: f64) -> f64 {
        let room = self.track.h - self.thumb[1];
        if room <= 0. { 0. } else { (top.clamp(0., room) - self.thumb[0]) / room * self.rows }
    }
}

impl Viewer {
    fn scroll_bar(&self, object: &BoardObject) -> Option<Bar> {
        let zoom = self.camera.zoom();
        let shown = self.edits.preview().map_or(object.frame, |moved| moved.shown(object, object.frame));
        let frame = self.camera.screen_frame(shown);
        match object.kind {
            Kind::Note => {
                let layout = NoteLayout::new(frame, zoom, object.content_zoom)?;
                note_editor::bar(&self.edits.texts, &self.notes, &object.id, object.rev, layout.rows, zoom)
            }
            Kind::Changes => self.changes.bar(&object.id, ChangesLayout::new(object, frame, zoom)?),
            Kind::Question => self.questions.bar(&object.id, frame, zoom),
            _ => None,
        }
    }

    /// The tile whose bar is at `at`.
    fn bar_at(&self, at: [f64; 2]) -> Option<(&BoardObject, Bar)> {
        if self.space_down || self.tool != Tool::Select {
            return None;
        }
        let scene = self.scene.as_ref()?;
        let members = self.active_group(scene).map(BoardObject::members);
        let object = Self::object_at(scene, self.camera, CanvasHit::Select { shapes: true }, self.edits.preview(), at, members)?;
        let bar = self.scroll_bar(object).filter(|bar| bar.track.contains(at))?;
        let resizes = self.selection.single() == Some(&object.id) && self.edit_scene().is_some()
            && Handle::at(self.camera.screen_frame(object.frame), at).is_some();
        (!resizes).then_some((object, bar))
    }

    /// Takes the bar under the mouse, or has it come there. As in the Mac app, that selects no tile.
    pub(super) fn bar_press(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) -> bool {
        let at = xy(event.position);
        if event.button != MouseButton::Left {
            return false;
        }
        let Some((object, bar)) = self.bar_at(at) else { return false };
        let [top, long] = bar.thumb;
        let under = at[1] - bar.track.y - top;
        let holds = if (0. ..=long).contains(&under) { under } else { long / 2. };
        self.bar = Some(Hand { id: object.id.clone(), holds: Some(holds) });
        self.drag = None;
        self.bar_move(at, true, cx);
        cx.notify();
        true
    }

    /// Moves the bar that the mouse holds, as long as it is `pressed`. Whether it holds one.
    pub(super) fn bar_move(&mut self, at: [f64; 2], pressed: bool, cx: &mut Context<Self>) -> bool {
        let Some(Hand { id, holds: Some(holds) }) = &self.bar else { return false };
        let (id, holds) = (id.clone(), *holds);
        if !pressed {
            self.bar = None;
            self.bar_hover(at, cx);
            cx.notify();
            return true;
        }
        let object = self.scene.as_ref().and_then(|scene| scene.object(&id));
        let Some((bar, kind, rev)) = object.and_then(|object| Some((self.scroll_bar(object)?, object.kind.clone(), object.rev))) else {
            return true;
        };
        let way = bar.way(at[1] - bar.track.y - holds);
        match kind {
            Kind::Note => drop(note_editor::scroll(&mut self.edits.texts, &mut self.notes, &id, rev, way)),
            Kind::Changes => drop(self.changes.scroll(&id, way)),
            _ => drop(self.questions.scroll(&id, way)),
        }
        cx.notify();
        true
    }

    /// Lights the bar under the mouse.
    pub(super) fn bar_hover(&mut self, at: [f64; 2], cx: &mut Context<Self>) {
        let over = self.bar_at(at).map(|(object, _)| object.id.clone());
        if over.as_ref() != self.bar.as_ref().map(|bar| &bar.id) {
            self.bar = over.map(|id| Hand { id, holds: None });
            cx.notify();
        }
    }

    /// The bar that the mouse is on, over that of its tile.
    pub(super) fn lit_bar(&self, cx: &Context<Self>) -> Option<Div> {
        let hand = self.bar.as_ref()?;
        let Bar { track, thumb: [top, long], .. } = self.scroll_bar(self.scene.as_ref()?.object(&hand.id)?)?;
        let zoom = self.camera.zoom();
        let wide = 6. * zoom;
        let thumb = div().absolute().right(pixels(1.5 * zoom)).top(pixels(top))
            .w(pixels(wide)).h(pixels(long)).rounded(pixels(wide / 2.)).bg(rgb(MUTED));
        // What the tile has under it does not get the press.
        Some(div().absolute().left(pixels(track.x)).top(pixels(track.y)).w(pixels(track.w)).h(pixels(track.h)).child(thumb)
            .on_mouse_down(MouseButton::Left, cx.listener(|viewer, event: &MouseDownEvent, _, cx| {
                if viewer.bar_press(event, cx) {
                    cx.stop_propagation();
                }
            })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bar_goes_with_the_mouse_from_end_to_end() {
        let bar = Bar::right_of(Frame { x: 0., y: 50., w: 200., h: 100. }, 1., [0., 20.], 40.);
        assert_eq!(bar.track, Frame { x: 190., y: 50., w: 10., h: 100. });
        assert_eq!([bar.way(0.), bar.way(40.), bar.way(80.), bar.way(500.)], [0., 20., 40., 40.]);
        let below = Bar { thumb: [80., 20.], ..bar };
        assert_eq!([below.way(-30.), below.way(80.)], [-40., 0.]);
        let whole = Bar { thumb: [0., 100.], ..below };
        assert_eq!(whole.way(30.), 0.);
    }
}
