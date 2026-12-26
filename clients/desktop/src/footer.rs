//! The one-row footer: the menu, the board tabs, a notice when there is one, the host, the zoom, and
//! what waits in the work panel. `"footer": "full"` shows the two-row one with every menu.
use super::{READ_ONLY, Viewer, edit_hint, icons, pixels, short_line};
use super::style::{control, icon_button};
use crate::palette::{ACCENT, BOARD, HAIRLINE, HIGHLIGHT, INK, MUTED, PANEL, STALE, rgb};
use crate::settings::{self, Footer, Side};
use gpui::{Context, Div, FontWeight, MouseButton, MouseDownEvent, Pixels, SharedString, div, prelude::*, px};

/// The slim footer's height at 100% chrome text.
pub(super) const SLIM: f64 = 32.;

impl Viewer {
    pub(super) fn slim_footer(&self) -> bool {
        settings::get().footer == Footer::Slim
    }

    /// The footer for a board whose link says `label` in `color`, at `zoom` as the reader sees it.
    pub(super) fn footer_row(&self, (label, color): (&'static str, u32), width: Pixels, zoom: String, cx: &Context<Self>) -> Div {
        let chrome = self.chrome_text();
        let narrow = width < chrome.px(560.);
        let button = || div().flex_none().h(chrome.px(24.)).px_2().flex().items_center().gap(px(6.)).rounded(control())
            .cursor_pointer().hover(|one| one.bg(rgb(HIGHLIGHT))).text_size(chrome.px(13.));
        let menu = (!cfg!(target_os = "macos")).then(|| {
            icon_button("menu", icons::MENU, self.open_menu.is_some(), 24., chrome)
                .on_mouse_down(MouseButton::Left, cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    viewer.toggle_menu(0, window, cx);
                }))
        });
        let said = || self.edits.footer_notice().or_else(|| edit_hint(self.edits.notice.as_ref(), self.tool)).map(|notice| (notice, MUTED));
        let notice = if label == "Live" {
            said()
        } else if label == READ_ONLY && let Some(said) = said() {
            Some(said)
        } else {
            let label = match self.live {
                Some(_) => SharedString::new_static(label),
                None => format!("{}   {label}", short_line(self.board_title())).into(),
            };
            Some((label, color))
        };
        let waiting = self.work.needs;
        let on = waiting > 0 || self.work.open;
        let panel = if self.work.side() == Side::Left { icons::PANEL_LEFT } else { icons::PANEL_RIGHT };
        let work = button().when(self.work.open, |one| one.bg(rgb(HIGHLIGHT))).text_color(rgb(if on { INK } else { MUTED }))
            .child(panel.draw(chrome.px(16.), if self.work.open { INK } else { MUTED })).child("Work")
            .children((waiting > 0).then(|| {
                div().h(chrome.px(16.)).min_w(chrome.px(16.)).px_1().flex().items_center().justify_center().rounded_full()
                    .bg(rgb(STALE)).text_color(rgb(BOARD)).text_size(chrome.px(11.)).font_weight(FontWeight::SEMIBOLD)
                    .child(waiting.to_string())
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|viewer, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                // A double click opens the panel, rather than to close it again at once.
                if event.click_count == 1 {
                    viewer.toggle_work(cx);
                }
            }));
        div().flex_none().h(pixels(self.footer_height(width))).flex().items_center().gap_1().px_1()
            .bg(rgb(PANEL)).border_t_1().border_color(rgb(HAIRLINE))
            .children(menu)
            .children(self.live.is_some().then(|| self.tab_strip(false, width, cx)))
            .child(div().flex_1().min_w_0().px_2().truncate().text_size(chrome.px(13.))
                .children(notice.map(|(notice, color)| div().truncate().text_color(rgb(color)).child(notice))))
            .children(self.update_item(cx))
            .children((!narrow && self.live.is_some() && self.connection.enabled).then(|| self.host_pill(cx)))
            .children((!zoom.is_empty()).then(|| {
                button().min_w(chrome.px(48.)).justify_center().text_color(rgb(if self.expanded_zoom() { ACCENT } else { MUTED })).child(zoom)
                    .on_mouse_down(MouseButton::Left, cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        if viewer.context_menu.take().is_none() {
                            viewer.open_zoom_menu(event.position, window, cx);
                        }
                        cx.notify();
                    }))
            }))
            .child(work)
    }

    /// Opens menu `index`, or closes the open one.
    fn toggle_menu(&mut self, index: usize, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if self.open_menu.take().is_none() && !self.dialogs().into_iter().any(|open| open) {
            self.open_menu_at(index);
            self.keyboard.focus(window, cx);
        }
        cx.notify();
    }
}
