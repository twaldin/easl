//! Text that an input method, a dead key or the Compose key makes for the terminal that has the keys.

use super::{SIDE, TOP, Viewer};
use crate::{terminal::Status, text_input::chorded, viewer::TILE_HEADER};
use gpui::{
    App, Bounds, Canvas, Context, Entity, InputHandler, Pixels, Point, UTF16Selection, Window, canvas, point,
    prelude::*, px,
};
use std::ops::Range;

struct Composing {
    viewer: Entity<Viewer>,
    /// The cell where the text goes, beside which an input method shows its list.
    bounds: Bounds<Pixels>,
}

impl Composing {
    fn set(&self, preedit: Option<String>, cx: &mut App) {
        self.viewer.update(cx, |viewer, cx| {
            if viewer.terminals.preedit != preedit {
                viewer.terminals.preedit = preedit;
                cx.notify();
            }
        });
    }
}

impl InputHandler for Composing {
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut App) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&mut self, _: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        let preedit = self.viewer.read(cx).terminals.preedit.as_ref()?;
        Some(0..preedit.encode_utf16().count())
    }

    fn text_for_range(
        &mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut App,
    ) -> Option<String> {
        None
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, window: &mut Window, cx: &mut App) {
        // A chord ends what a dead key began, and types nothing of it.
        let text = if chorded(window.modifiers()) { "" } else { text };
        self.viewer.update(cx, |viewer, cx| viewer.terminal_composed(text, cx));
    }

    fn replace_and_mark_text_in_range(
        &mut self, _: Option<Range<usize>>, text: &str, _: Option<Range<usize>>, _: &mut Window, cx: &mut App,
    ) {
        self.set((!text.is_empty()).then(|| text.to_owned()), cx);
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut App) {
        // AppKit takes what was composed, and others drop it.
        if cfg!(target_os = "macos") {
            self.viewer.update(cx, |viewer, cx| {
                let text = viewer.terminals.preedit.take().unwrap_or_default();
                viewer.terminal_composed(&text, cx);
            });
        } else {
            self.set(None, cx);
        }
    }

    fn bounds_for_range(&mut self, _: Range<usize>, _: &mut Window, _: &mut App) -> Option<Bounds<Pixels>> {
        Some(self.bounds)
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut App) -> Option<usize> {
        None
    }
}

impl Viewer {
    /// Hears for the terminal that has the keys what input methods make, while nothing else does.
    pub(crate) fn terminal_input(&self, cx: &Context<Self>) -> Option<Canvas<()>> {
        let id = self.terminals.typing()?;
        if self.composer_owns_input() || self.dialogs().into_iter().any(|open| open) {
            return None;
        }
        let object = self.scene.as_ref()?.object(id)?;
        let (_, picture) = self.terminals.attached.get(id)?.picture.as_ref()?;
        let frame = self.edits.preview().map_or(object.frame, |moved| moved.shown(object, object.frame));
        let frame = self.camera.screen_frame(frame);
        let body = [frame.x + 1. + SIDE, frame.y + 1. + TILE_HEADER + TOP].map(|at| px(at as f32));
        let bounds = picture.place(point(body[0], body[1]))?;
        let viewer = cx.entity();
        Some(canvas(|_, _, _| (), move |_, (), window, cx| {
            let keyboard = viewer.read(cx).keyboard.clone();
            window.handle_input(&keyboard, Composing { viewer, bounds }, cx);
        }).absolute().size_0())
    }

    pub(super) fn terminal_composed(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.terminals.preedit.take().is_some() {
            cx.notify();
        }
        let ready = self.terminals.typing().and_then(|id| self.terminals.attached.get(id))
            .is_some_and(|entry| matches!(entry.session.snapshot().status, Status::Ready));
        if ready && !text.is_empty() {
            self.type_into_terminal(text.as_bytes().to_vec(), text.as_bytes(), cx);
        }
    }
}
