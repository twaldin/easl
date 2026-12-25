//! Text that an input method, a dead key or the Compose key makes for the page that has the keys.

use super::{Viewer, browser_tiles::Browsers};
use crate::text_input::chorded;
use gpui::{
    App, Bounds, Canvas, Context, Entity, InputHandler, Pixels, Point, UTF16Selection, Window, canvas, prelude::*,
};
use serde_json::json;
use std::ops::Range;

struct Composing {
    viewer: Entity<Viewer>,
    /// The caret, beside which an input method shows its list.
    bounds: Bounds<Pixels>,
}

impl InputHandler for Composing {
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut App) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&mut self, _: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        let length = self.viewer.read(cx).browsers.composing();
        (length > 0).then_some(0..length)
    }

    fn text_for_range(
        &mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut App,
    ) -> Option<String> {
        None
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, window: &mut Window, cx: &mut App) {
        // A chord ends what a dead key began, and types nothing of it.
        let chord = chorded(window.modifiers());
        self.viewer.update(cx, |viewer, _| {
            if chord { viewer.browsers.compose("", 0, 0) } else { viewer.browsers.commit(text) }
        });
    }

    fn replace_and_mark_text_in_range(
        &mut self, _: Option<Range<usize>>, text: &str, selected: Option<Range<usize>>, _: &mut Window, cx: &mut App,
    ) {
        let end = text.encode_utf16().count();
        let Range { start, end } = selected.unwrap_or(end..end);
        self.viewer.update(cx, |viewer, _| viewer.browsers.compose(text, start, end.saturating_sub(start)));
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut App) {
        // AppKit takes what was composed, and others drop it.
        self.viewer.update(cx, |viewer, _| {
            if cfg!(target_os = "macos") { viewer.browsers.unmark() } else { viewer.browsers.compose("", 0, 0) }
        });
    }

    fn bounds_for_range(&mut self, _: Range<usize>, _: &mut Window, _: &mut App) -> Option<Bounds<Pixels>> {
        Some(self.bounds)
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut App) -> Option<usize> {
        None
    }
}

impl Browsers {
    /// Shows in the page what is composed so far. Nothing cancels it.
    pub(super) fn compose(&mut self, text: &str, start: usize, length: usize) {
        let units = text.encode_utf16().count();
        if units > 0 || self.composing() > 0 {
            self.composed(units, json!({"kind":"compose", "text":text, "start":start, "length":length}));
        }
    }

    fn commit(&mut self, text: &str) {
        self.composed(0, json!({"kind":"text", "text":text}));
    }

    fn unmark(&mut self) {
        self.composed(0, json!({"kind":"unmark"}));
    }
}

impl Viewer {
    /// Hears for the page that has the keys what input methods make, while nothing else does.
    pub(super) fn browser_input(&self, window: &Window, cx: &Context<Self>) -> Option<Canvas<()>> {
        let bounds = self.browser_caret(self.browser_typing(window)?)?;
        let viewer = cx.entity();
        Some(canvas(|_, _, _| (), move |_, (), window, cx| {
            let keyboard = viewer.read(cx).keyboard.clone();
            window.handle_input(&keyboard, Composing { viewer, bounds }, cx);
        }).absolute().size_0())
    }
}
