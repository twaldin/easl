use super::super::{Viewer, browser_host::Inspected};
use crate::{palette::{INK, MUTED, TILE, RAISED, rgb}, settings};
use easl_desktop::BoardObject;
use gpui::{Context, FocusHandle, Render, SharedString, TitlebarOptions, Window, WindowOptions, div, prelude::*, px};

struct Inspector {
    value: Inspected,
    keyboard: FocusHandle,
}

impl Render for Inspector {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().id("web-inspector").track_focus(&self.keyboard).size_full().overflow_y_scroll()
            .bg(rgb(TILE)).text_color(rgb(INK)).font_family(settings::ui_font())
            .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    window.remove_window();
                }
            }))
            .p_4().flex().flex_col().gap_4()
            .child(div().flex_none().text_color(rgb(MUTED)).child("Element"))
            .child(div().flex_none().p_3().bg(rgb(RAISED)).font_family(settings::mono())
                .text_size(px(13.)).child(SharedString::from(self.value.markup.clone())))
            .child(div().flex_none().text_color(rgb(MUTED)).child("Computed"))
            .children(self.value.styles.iter().map(|(name, value)| {
                div().flex().flex_none().gap_4().text_size(px(13.))
                    .child(div().w(px(140.)).flex_none().text_color(rgb(MUTED)).child(name.clone()))
                    .child(value.clone())
            }))
    }
}

impl Viewer {
    pub(in super::super) fn browser_inspection_point(&self, object: &BoardObject, aim: Option<[f64; 2]>) -> Option<[f64; 2]> {
        let (job, picture) = self.browsers.picture(object)?;
        if !self.browsers.is_own(job.ticket) { return None; }
        Some(aim.and_then(|at| self.browser_at(at, true).filter(|target| target.ticket == job.ticket).map(|target| target.point(at)))
            .unwrap_or(picture.size.map(|side| side / 2.)))
    }

    pub(in super::super) fn inspect_browser(&mut self, id: &str, point: [f64; 2], cx: &mut Context<Self>) {
        let Some(page) = self.scene.as_ref().and_then(|board| board.object(id))
            .and_then(|object| self.browsers.picture(object))
            .and_then(|(job, _)| self.browsers.own_page(job.ticket)) else { return };
        cx.spawn(async move |viewer, cx| {
            let Some(value) = page.inspect(point).await else {
                let _ = viewer.update(cx, |viewer, cx| {
                    viewer.edits.notice = Some("Couldn't inspect the page".into());
                    cx.notify();
                });
                return;
            };
            cx.update(|cx| {
                let _ = cx.open_window(WindowOptions {
                    titlebar: Some(TitlebarOptions { title: Some("Web Inspector".into()), ..Default::default() }),
                    ..Default::default()
                }, |window, cx| cx.new(|cx| {
                    let keyboard = cx.focus_handle();
                    keyboard.focus(window, cx);
                    Inspector { value, keyboard }
                }));
            });
        }).detach();
    }
}
