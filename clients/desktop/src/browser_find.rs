use super::super::{Viewer, ZoomText, icons, style::floating, tile_frame::control, xy};
use super::super::browser_host::{Found, Live};
use crate::{palette::{INK, MUTED, SELECTED_TEXT, rgb}, settings};
use easl_desktop::{BoardObject, Frame};
use gpui::{Context, Div, KeyDownEvent, MouseButton, MouseDownEvent, Stateful, Task, Window, div, prelude::*, px};
use std::{sync::{Arc, atomic::{AtomicU64, Ordering}}, time::Duration};
use unicode_segmentation::UnicodeSegmentation;

static OWNERS: AtomicU64 = AtomicU64::new(1);
const LONGEST: usize = 512;

pub(super) struct Find {
    ticket: u64,
    owner: u64,
    page: Arc<Live>,
    query: String,
    replace: bool,
    found: Option<Found>,
    request: Option<Task<()>>,
    steps: i64,
}

impl Drop for Find {
    fn drop(&mut self) {
        self.request.take();
        let page = self.page.clone();
        let owner = self.owner;
        smol::spawn(async move { page.find(owner, "close", "", 0).await; }).detach();
    }
}

impl Find {
    fn new(ticket: u64, page: Arc<Live>) -> Self {
        Self { ticket, owner: OWNERS.fetch_add(1, Ordering::Relaxed), page, query: String::new(), replace: false, found: None, request: None, steps: 0 }
    }

    fn status(&self) -> String {
        if self.query.is_empty() { return String::new(); }
        match &self.found {
            Some(Found { count: 0, .. }) => "No results".into(),
            Some(Found { count, at }) => format!("{at} of {count}"),
            None if self.request.is_some() => "…".into(),
            None => "Can't search".into(),
        }
    }

    fn edit(&mut self, typed: Option<&str>) {
        if std::mem::take(&mut self.replace) { self.query.clear(); }
        match typed {
            Some(text) if self.query.len() + text.len() <= LONGEST => self.query.push_str(text),
            Some(_) => {}
            None => if let Some((at, _)) = self.query.grapheme_indices(true).next_back() { self.query.truncate(at); },
        }
    }
}

impl Viewer {
    pub(in super::super) fn browser_find_key(&mut self, event: &KeyDownEvent, held: bool, opens: bool, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some(ticket) = self.browser_typing(window) else { return false };
        if opens {
            let Some(page) = self.browsers.own_page(ticket) else { return false };
            if !held {
                if self.browsers.find.as_ref().is_none_or(|find| find.ticket != ticket) {
                    self.browsers.find = Some(Find::new(ticket, page));
                }
                if let Some(find) = self.browsers.find.as_mut() { find.replace = true; }
                cx.notify();
            }
            cx.stop_propagation();
            return true;
        }
        let Some(find) = self.browsers.find.as_mut().filter(|find| find.ticket == ticket) else { return false };
        let key = crate::answering::typed_key(event);
        let primary = if cfg!(target_os = "macos") { key.modifiers.platform } else { key.modifiers.control };
        let chord = key.modifiers.control || key.modifiers.platform || key.modifiers.alt;
        match key.key.as_str() {
            "escape" => { self.browsers.find = None; }
            "enter" => self.step_browser_find(key.modifiers.shift, cx),
            "a" if primary => find.replace = true,
            "v" if primary && !held => {
                let owner = find.owner;
                let read = crate::clipboard::text(cx, 0, crate::text_input::clipboard_request_id());
                cx.spawn(async move |viewer, cx| {
                    let Some(text) = read.await.map(|text| text.into_text()) else { return };
                    let _ = viewer.update(cx, |viewer, cx| {
                        if let Some(find) = viewer.browsers.find.as_mut().filter(|find| find.owner == owner) {
                            find.edit(Some(text.lines().next().unwrap_or_default()));
                            viewer.search_browser("search", 0, cx);
                            cx.notify();
                        }
                    });
                }).detach();
            }
            "backspace" if !chord => {
                find.edit(None);
                self.search_browser("search", 0, cx);
            }
            _ if !chord => if let Some(text) = key.key_char.as_deref().filter(|text| !text.contains(char::is_control)) {
                find.edit(Some(text));
                self.search_browser("search", 0, cx);
            },
            _ => return false,
        }
        cx.stop_propagation();
        cx.notify();
        true
    }

    fn step_browser_find(&mut self, back: bool, cx: &mut Context<Self>) {
        let Some(find) = &mut self.browsers.find else { return };
        find.replace = false;
        let step = if back { -1 } else { 1 };
        if find.request.is_some() {
            find.steps += step;
        } else {
            self.search_browser("step", step, cx);
        }
    }

    fn search_browser(&mut self, action: &'static str, step: i64, cx: &mut Context<Self>) {
        let Some(find) = &mut self.browsers.find else { return };
        let (owner, page, query) = (find.owner, find.page.clone(), find.query.clone());
        if action == "search" {
            find.found = None;
            find.steps = 0;
        }
        find.request = Some(cx.spawn(async move |viewer, cx| {
            if action == "search" { smol::Timer::after(Duration::from_millis(65)).await; }
            let result = page.find(owner, action, &query, step).await;
            let _ = viewer.update(cx, |viewer, cx| {
                if let Some(find) = viewer.browsers.find.as_mut().filter(|find| find.owner == owner) {
                    find.found = result;
                    find.request = None;
                    let steps = std::mem::take(&mut find.steps);
                    if steps != 0 { viewer.search_browser("step", steps, cx); }
                    cx.notify();
                }
            });
        }));
    }

    pub(in super::super) fn browser_find_bar(&self, object: &BoardObject, frame: Frame, zoom: f64, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let find = self.browsers.find.as_ref()?;
        if !self.browsers.holds_keys(find.ticket) || self.selection.single() != Some(object.id.as_str()) {
            return None;
        }
        let top = super::body(frame, zoom)?.y - frame.y;
        let ticket = find.ticket;
        let zoom = zoom as f32;
        let size = |at: f32| px(at * zoom);
        let press = |act: fn(&mut Viewer, &mut Context<Viewer>)| {
            cx.listener(move |viewer: &mut Viewer, event: &MouseDownEvent, _, cx| {
                if viewer.browser_at(xy(event.position), false).is_some_and(|target| target.ticket == ticket) {
                    cx.stop_propagation();
                    act(viewer, cx);
                    cx.notify();
                }
            })
        };
        let button = |id: &str, icon, title: &str, act| {
            control(id.to_owned().into(), icon, title.to_owned().into(), zoom, px(11.)).on_mouse_down(MouseButton::Left, press(act))
        };
        let wide = (frame.w as f32 / zoom - 16.).min(300.);
        if wide < 150. { return None; }
        let field = div().min_w_0().flex_1().flex().items_center().overflow_hidden()
            .when(find.query.chars().count() as f32 * 7. > wide - 145., |field| field.justify_end())
            .font_family(settings::mono());
        let field = if find.query.is_empty() {
            field.child("▏").child(div().text_color(rgb(MUTED)).child(ZoomText::new("Find", zoom)))
        } else {
            field.child(div().flex_none().when(find.replace, |text| text.bg(rgb(SELECTED_TEXT)))
                .child(ZoomText::new(find.query.clone(), zoom)))
                .when(!find.replace, |field| field.child("▏"))
        };
        Some(floating(div()).id("browser-find").occlude().absolute()
            .top(px(top as f32) + size(4.)).right(size(8.)).w(size(wide)).h(size(30.))
            .rounded(size(6.)).pl(size(10.)).pr(size(4.)).flex().items_center()
            .font_family(settings::ui_font()).text_size(size(12.)).text_color(rgb(INK))
            .on_mouse_down(MouseButton::Left, press(|_, _| {}))
            .child(field)
            .child(div().flex_none().px(size(6.)).text_color(rgb(MUTED)).child(ZoomText::new(find.status(), zoom)))
            .child(button("browser-find-previous", icons::UP, "Previous Match   Shift+Enter", |viewer, cx| viewer.step_browser_find(true, cx)))
            .child(button("browser-find-next", icons::DOWN, "Next Match   Enter", |viewer, cx| viewer.step_browser_find(false, cx)))
            .child(button("browser-find-close", icons::CLOSE, "Close   Esc", |viewer, _| viewer.browsers.find = None)))
    }
}
