//! The one-row footer: the menu, the board tabs, a notice when there is one, the host, the zoom, and
//! what waits in the work panel. `"footer": "full"` shows the two-row one with every menu.
use super::menu::Rows;
use super::shortcuts_config::Action;
use super::{READ_ONLY, Viewer, edit_hint, icons, pixels, short_line};
use super::canvas_edit::ContentZoom;
use super::style::{control, icon_button, tip};
use crate::palette::{ACCENT, BOARD, HAIRLINE, HIGHLIGHT, INK, MUTED, PANEL, STALE, rgb};
use crate::settings::{self, Footer, Side};
use gpui::{Context, Div, FontWeight, MouseButton, MouseDownEvent, Pixels, SharedString, Stateful, div, prelude::*, px};

/// The slim footer's height at 100% chrome text.
pub(super) const SLIM: f64 = 32.;

impl Viewer {
    /// `button` of the bottom bar, with its tooltip while no menu is over that.
    pub(super) fn bar_tip(&self, button: Stateful<Div>, does: impl Into<SharedString>, key: Option<SharedString>) -> Stateful<Div> {
        button.when(self.menu.is_none(), |button| button.tooltip(tip(does, key, self.chrome_text())))
    }

    pub(super) fn slim_footer(&self) -> bool {
        settings::get().footer == Footer::Slim
    }

    pub(super) fn footer_notice(&self) -> Option<SharedString> {
        self.edits.footer_notice()
            .or_else(|| self.edits.notice.as_ref().and_then(|notice| edit_hint(Some(notice), self.tool)))
            .or_else(|| settings::get().recovery.clone())
    }

    /// The footer for a board whose link says `label` in `color`, at `zoom` as the reader sees it.
    pub(super) fn footer_row(&self, (label, color): (&'static str, u32), width: Pixels, zoom: String, cx: &Context<Self>) -> Div {
        let chrome = self.chrome_text();
        let narrow = width < chrome.px(560.);
        let button = || div().flex_none().h(chrome.px(24.)).px_2().flex().items_center().gap(px(6.)).rounded(control())
            .cursor_pointer().hover(|one| one.bg(rgb(HIGHLIGHT))).text_size(chrome.px(13.));
        let menu = (!cfg!(target_os = "macos")).then(|| {
            self.bar_tip(icon_button("menu", icons::MENU, self.menu_is_from(&self.buttons.app), 24., chrome), "Menu", Some("F10".into()))
                .child(self.buttons.app.follow())
                .on_mouse_down(MouseButton::Left, cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    viewer.toggle_app_menu(window, cx);
                }))
        });
        let said = || self.footer_notice().or_else(|| edit_hint(None, self.tool)).map(|notice| (notice, MUTED));
        let notice = if label == "Live" {
            said()
        } else if label == READ_ONLY && let Some(said) = said() {
            Some(said)
        } else {
            let label = match self.live {
                Some(_) if label == READ_ONLY && self.on_mac_app() => "Read only while easl.app runs".into(),
                Some(_) => SharedString::new_static(label),
                None => format!("{}   {label}", short_line(self.board_title())).into(),
            };
            Some((label, color))
        };
        let waiting = self.work.needs;
        let on = waiting > 0 || self.work.open;
        let panel = if self.work.side() == Side::Left { icons::PANEL_LEFT } else { icons::PANEL_RIGHT };
        let work = self.bar_tip(button().id("work"), "Work Panel", Some("H".into())).when(self.work.open, |one| one.bg(rgb(HIGHLIGHT))).text_color(rgb(if on { INK } else { MUTED }))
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
                self.bar_tip(button().id("zoom"), "Zoom", None).min_w(chrome.px(48.)).justify_center().text_color(rgb(if self.expanded_zoom() { ACCENT } else { MUTED })).child(zoom)
                    .when(self.menu_is_from(&self.buttons.zoom), |one| one.bg(rgb(HIGHLIGHT)))
                    .child(self.buttons.zoom.follow())
                    .on_mouse_down(MouseButton::Left, cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        viewer.toggle_menu(Self::zoom_rows, |buttons| &buttons.zoom, true, window, cx);
                    }))
            }))
            .child(work)
    }

    /// How far the board is zoomed, and the tile that is selected.
    fn zoom_rows(&self) -> Rows {
        let mut rows = Rows::default();
        let now = (self.camera.zoom() * 100.).round() as u32;
        for action in [Action::ZoomIn, Action::ZoomOut] {
            rows.run(action);
        }
        rows.rule();
        rows.run(Action::ZoomFit);
        for percent in [50, 75, 100, 200].into_iter().take(if self.expanded_zoom() { 4 } else { 3 }) {
            let item = if percent == 100 {
                let item = rows.run(Action::ActualSize);
                item.label = "100%".into();
                item
            } else {
                rows.call(format!("{percent}%"), move |viewer, window, _| viewer.zoom_level(f64::from(percent) / 100., viewer.viewport(window)))
            };
            item.check(now == percent).only(self.zoom_clamp.is_none());
            if percent == 50 {
                item.key = Some("3".into());
            }
        }
        rows.rule();
        rows.run(Action::AllowExpandedZoom).check(self.expanded_zoom());
        let zooms = self.scene.as_ref().is_some_and(|scene| self.selection.objects(scene).any(|tile| ContentZoom::level(tile).is_some()));
        if zooms && self.writable_scene().is_some() {
            rows.rule();
            rows.title("Selected Tile");
            for action in [Action::ZoomContentIn, Action::ZoomContentOut, Action::ResetContentZoom] {
                rows.run(action);
            }
        }
        rows
    }
}
