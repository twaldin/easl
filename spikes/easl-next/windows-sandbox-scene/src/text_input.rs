use crate::scene::Scene;
use cef::{ImplBrowserHost, Range as CefRange};
use gpui::{Bounds, Context, EntityInputHandler, Pixels, Point, UTF16Selection, Window};
use std::ops::Range;

fn cef_range(range: Range<usize>) -> CefRange {
    CefRange {
        from: u32::try_from(range.start).expect("CEF UTF-16 range start"),
        to: u32::try_from(range.end).expect("CEF UTF-16 range end"),
    }
}

impl EntityInputHandler for Scene {
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        if let Some((host, pose)) = self.focused_browser(window) {
            host.ime_commit_text(Some(&text.into()), range.map(cef_range).as_ref(), 0);
            println!(
                "GPUI_BROWSER_TEXT pose={pose} units={}",
                text.encode_utf16().count()
            );
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        if let Some((host, _)) = self.focused_browser(window) {
            let selection = selection.unwrap_or_else(|| {
                let end = text.encode_utf16().count();
                end..end
            });
            host.ime_set_composition(
                Some(&text.into()),
                None,
                range.map(cef_range).as_ref(),
                Some(&cef_range(selection)),
            );
        }
    }

    fn unmark_text(&mut self, window: &mut Window, _: &mut Context<Self>) {
        if let Some((host, _)) = self.focused_browser(window) {
            host.ime_finish_composing_text(0);
        }
    }

    // CEF owns the editor; the probe does not mirror its selection or layout into GPUI.
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        None
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        None
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
