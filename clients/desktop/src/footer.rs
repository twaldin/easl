//! The one-row footer: the menu, the board tabs, a notice when there is one, the host, what waits
//! in the work panel, and the zoom. `"footer": "full"` shows the two-row one with every menu.
use super::{MENUS, READ_ONLY, Viewer, app_menu, edit_hint, pixels, short_line};
use crate::palette::{ACCENT, BOARD, HAIRLINE, HIGHLIGHT, INK, MUTED, PANEL, rgb};
use crate::settings::{self, Footer};
use gpui::{Context, Div, FontWeight, MouseButton, MouseDownEvent, Pixels, SharedString, canvas, div, fill, point, prelude::*, px, size};

/// The slim footer's height at 100% chrome text.
pub(super) const SLIM: f64 = 32.;

/// Three lines, as the menu button.
fn menu_glyph(color: u32) -> impl IntoElement {
    canvas(|_, _, _| (), move |bounds, (), window, _| {
        for row in [-4., 0., 4.] {
            let origin = bounds.center() + point(px(-6.), px(row - 0.75));
            window.paint_quad(fill(gpui::Bounds::new(origin, size(px(12.), px(1.5))), rgb(color)));
        }
    }).size(px(16.))
}

impl Viewer {
    pub(super) fn slim_footer(&self) -> bool {
        settings::get().footer == Footer::Slim
    }

    /// The footer for a board whose link says `label` in `color`, at `zoom` as the reader sees it.
    pub(super) fn footer_row(&self, (label, color): (&'static str, u32), width: Pixels, zoom: String, cx: &Context<Self>) -> Div {
        let chrome = self.chrome_text();
        let narrow = width < chrome.px(560.);
        let button = || div().flex_none().h(chrome.px(22.)).px(px(6.)).flex().items_center().gap(px(6.)).rounded(px(5.))
            .cursor_pointer().hover(|one| one.bg(rgb(HIGHLIGHT))).text_size(chrome.px(12.));
        let menu = (!cfg!(target_os = "macos")).then(|| {
            let open = self.open_menu.is_some();
            button().when(open, |one| one.bg(rgb(HIGHLIGHT))).child(menu_glyph(if open { INK } else { MUTED }))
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
        let work = button().when(self.work.open, |one| one.bg(rgb(HIGHLIGHT)))
            .text_color(rgb(if waiting > 0 || self.work.open { INK } else { MUTED })).child("Work")
            .children((waiting > 0).then(|| {
                div().h(chrome.px(16.)).min_w(chrome.px(16.)).px(px(5.)).flex().items_center().justify_center().rounded(px(8.))
                    .bg(rgb(ACCENT)).text_color(rgb(BOARD)).text_size(chrome.px(10.)).font_weight(FontWeight::SEMIBOLD)
                    .child(waiting.to_string())
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|viewer, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                // A double click opens the panel, rather than to close it again at once.
                if event.click_count == 1 {
                    viewer.toggle_work(cx);
                }
            }));
        div().flex_none().h(pixels(self.footer_height(width))).flex().items_center().gap_2().px_2()
            .bg(rgb(PANEL)).border_t_1().border_color(rgb(HAIRLINE))
            .children(menu)
            .children(self.live.is_some().then(|| self.tab_strip(false, width, cx)))
            .child(div().flex_1().min_w_0().truncate().text_size(chrome.px(12.))
                .children(notice.map(|(notice, color)| div().truncate().text_color(rgb(color)).child(notice))))
            .children(self.update_item(cx))
            .children((!narrow && self.live.is_some() && self.connection.enabled).then(|| self.host_pill(cx)))
            .child(work)
            .children((!zoom.is_empty()).then(|| {
                button().min_w(chrome.px(48.)).justify_end().text_color(rgb(if self.expanded_zoom() { ACCENT } else { MUTED })).child(zoom)
                    .on_mouse_down(MouseButton::Left, cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        let view = MENUS.iter().position(|&menu| menu == "View").unwrap_or(0);
                        viewer.toggle_menu(view, window, cx);
                    }))
            }))
    }

    /// Opens menu `index`, or closes the open one.
    fn toggle_menu(&mut self, index: usize, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if self.open_menu.take().is_none() && !self.dialogs().into_iter().any(|open| open) {
            self.open_menu = Some(index);
            self.menu_scroll.set_offset(app_menu::TOP);
            self.keyboard.focus(window, cx);
        }
        cx.notify();
    }
}
