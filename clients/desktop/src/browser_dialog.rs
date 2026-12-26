use super::{ChromeTextSize, HIGHLIGHT, PANEL, Viewer, browser_tiles::PROMPT_BYTES, browser_upload, connect::button, field_frame, input_handler, list_row, modal, short_line, shortcut, style};
use crate::answering::Pasted;
use crate::clipboard;
use crate::palette::{MUTED, rgb};
use crate::text_input::{self, Composition, Edit, Key, LINE, TextInput, Waiting, clipboard_request_id};
use easl_desktop::{Frame, browser_surface::{Answer, AnswerOutcome, AnswerValue, Dialog, DialogKind, Input, Secret, SelectMenu, Take}};
use gpui::{AnyElement, Context, CursorStyle, Div, Keystroke, MouseButton, MouseDownEvent, ScrollStrategy, UniformListScrollHandle, Window, div, prelude::*, px, uniform_list};
use std::ops::Range;

const SELECT_PAGE: usize = 8;
const SELECT_ROW: f32 = 26.;
const SELECT_PAD: f32 = 4.;

pub(super) struct PageDialog {
    pub(super) ticket: u64,
    pub(super) id: String,
    origin: String,
    message: String,
    kind: PageKind,
    submitting: bool,
    rejected: bool,
}

enum PageKind {
    Alert,
    Confirm,
    Permission { allow_focused: bool },
    Prompt(Box<Prompt>),
    Login(Box<Login>),
    Select(Select),
    File { multiple: bool, take: Take, started: bool },
}

struct Login {
    user: Prompt,
    password: Prompt,
    password_focused: bool,
}

struct Select {
    rows: Vec<SelectRow>,
    chosen: Option<usize>,
    anchor: Option<[i32; 4]>,
    label_width: f32,
    scroll: UniformListScrollHandle,
}

struct SelectRow {
    label: String,
    choice: Option<usize>,
    heading: bool,
    grouped: bool,
}

impl Select {
    fn new(menu: SelectMenu) -> Self {
        let mut groups = menu.groups.into_iter().peekable();
        let mut rows = Vec::with_capacity(menu.choices.len() + groups.len());
        let (mut end, mut chosen) = (0, None);
        for (index, label) in menu.choices.into_iter().enumerate() {
            if let Some((start, until, title)) = groups.next_if(|group| group.0 <= index)
                && start == index && until > index
            {
                end = until;
                rows.push(SelectRow { label: title, choice: None, heading: true, grouped: false });
            }
            if menu.selected == Some(index) {
                chosen = Some(rows.len());
            }
            rows.push(SelectRow {
                label,
                choice: menu.disabled.binary_search(&index).is_err().then_some(index),
                heading: false,
                grouped: index < end,
            });
        }
        let label_width = rows.iter().map(|row| row.label.chars().take(72).count() + if row.grouped { 2 } else { 0 })
            .max().unwrap_or(0) as f32 * 7. + 24.;
        let mut select = Self { rows, chosen: None, anchor: menu.anchor, label_width, scroll: UniformListScrollHandle::new() };
        if let Some(row) = chosen.or_else(|| select.rows.iter().position(|row| row.choice.is_some())) {
            select.choose(row);
        }
        select
    }

    fn value(&self) -> Option<usize> {
        self.rows.get(self.chosen?)?.choice
    }

    fn choose(&mut self, index: usize) {
        self.chosen = Some(index);
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
    }

    fn key(&mut self, key: &str) -> bool {
        let ready = |index: &usize| self.rows[*index].choice.is_some();
        let len = self.rows.len();
        let here = self.chosen.unwrap_or(0);
        let next = match key {
            "up" => (0..here).rev().find(ready),
            "down" => (here + 1..len).find(ready),
            "home" => (0..len).find(ready),
            "end" => (0..len).rev().find(ready),
            "pageup" => (0..here.saturating_sub(SELECT_PAGE - 1)).rev().find(ready).or_else(|| (0..here).find(ready)),
            "pagedown" => (here + SELECT_PAGE..len).find(ready).or_else(|| (here + 1..len).rev().find(ready)),
            key if key.chars().count() == 1 => {
                let prefix = key.to_lowercase();
                (here + 1..len).chain(0..(here + 1).min(len))
                    .find(|i| ready(i) && self.rows[*i].label.to_lowercase().starts_with(&prefix))
            }
            _ => return false,
        };
        if let Some(row) = next {
            self.choose(row);
        }
        true
    }
}

/// Edge of the field, a readable list, and the space above and below it.
fn select_bounds(anchor: Frame, [w, h]: [f64; 2], [width, height]: [f64; 2]) -> Frame {
    const GAP: f64 = 3.;
    const MARGIN: f64 = 4.;
    let width = width.max(anchor.w).min((w - 2. * MARGIN).max(0.));
    let top = (anchor.y - GAP).clamp(MARGIN.min(h), h);
    let bottom = (anchor.y + anchor.h + GAP).clamp(0., (h - MARGIN).max(0.));
    let above = (top - MARGIN).max(0.);
    let below = (h - MARGIN - bottom).max(0.);
    let flip = below < height && above > below;
    let height = height.min(if flip { above } else { below });
    Frame {
        x: anchor.x.clamp(MARGIN, (w - MARGIN - width).max(MARGIN)),
        y: if flip { top - height } else { bottom },
        w: width,
        h: height,
    }
}

pub(super) struct Prompt {
    pub(super) input: TextInput,
    pub(super) composition: Composition,
    waiting: Waiting<TextInput>,
    limit_hit: bool,
    session: u64,
    pub(super) secret: bool,
    secret_paste: Option<u64>,
}

impl Drop for Prompt {
    fn drop(&mut self) {
        if !self.ready() {
            clipboard::abandon(self.session);
        }
        if self.secret {
            drop(self.input.take_secret());
        }
    }
}

impl Prompt {
    fn new(mut text: String, session: u64, secret: bool) -> Self {
        let limit_hit = text.len() > PROMPT_BYTES;
        if limit_hit {
            text = text[..text.floor_char_boundary(PROMPT_BYTES)].to_owned();
        }
        Self {
            input: TextInput::limited(text, LINE, PROMPT_BYTES),
            composition: if secret { Composition::secret() } else { Composition::default() },
            waiting: Waiting::default(),
            limit_hit,
            session,
            secret,
            secret_paste: None,
        }
    }

    fn ready(&self) -> bool {
        self.waiting.is_empty() && self.secret_paste.is_none()
    }

    pub(super) fn mark(&mut self, range: Option<Range<usize>>, text: &str, selected: Option<Range<usize>>) -> bool {
        if self.secret && let Some(id) = self.secret_paste.take() {
            clipboard::forget(id);
        }
        if text.len() > PROMPT_BYTES {
            self.limit_hit = true;
            return true;
        }
        self.composition.mark(&self.input, range, text, selected, cfg!(target_os = "macos"))
    }

    pub(super) fn commit(&mut self, range: Option<Range<usize>>, text: &str) -> bool {
        let was_limited = self.limit_hit;
        let secret = self.secret;
        if secret && let Some(id) = self.secret_paste.take() {
            clipboard::forget(id);
        }
        if text.len() > PROMPT_BYTES {
            self.limit_hit = true;
            return true;
        }
        let changed = self.composition.try_commit(&mut self.input, range, text, |input, at, text| {
            if secret { input.insert_secret(at, text) } else { self.waiting.type_text(input, at, text).is_some() }
        });
        self.limit_hit = changed.is_none();
        changed.unwrap_or(true) || was_limited
    }

    pub(super) fn uncompose(&mut self, accept: bool) -> bool {
        if !accept {
            return self.composition.unmark();
        }
        if self.composition.is_empty() {
            return false;
        }
        self.commit_for_answer();
        true
    }

    fn commit_for_answer(&mut self) -> bool {
        if self.composition.is_empty() {
            self.limit_hit |= self.input.len() > PROMPT_BYTES;
            return !self.limit_hit;
        }
        self.limit_hit = !self.composition.try_accept(|at, text| {
            if self.secret { self.input.insert_secret(at, text) } else { self.waiting.type_text(&mut self.input, at, text).is_some() }
        });
        !self.limit_hit
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn limit_hit(&self) -> bool {
        self.limit_hit
    }

    fn paste(&mut self, id: u64, text: Option<String>) {
        let mut keep = self.composition.held();
        if let Some(heard) = self.waiting.came(&mut self.input, id, text, keep.as_mut_slice()) {
            self.limit_hit = heard.full;
        }
        self.composition.moved(&self.input, keep);
    }

    fn clear_secret(&mut self) {
        if let Some(id) = self.secret_paste.take() {
            clipboard::forget(id);
        }
        self.composition.unmark();
        drop(self.input.take_secret());
    }

    fn render(&self, focused: bool, placeholder: &'static str, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let composing = focused.then(|| self.composition.composing()).flatten();
        field_frame(focused)
            .h(chrome.px(32.))
            .text_size(chrome.px(13.))
            .cursor(CursorStyle::IBeam)
            .child(if self.secret {
                text_input::render_masked(&self.input, composing, focused, placeholder)
            } else {
                text_input::render(&self.input, composing, focused, placeholder)
            })
            .when(focused, |field| field.child(input_handler(cx)))
    }
}

impl PageDialog {
    pub(super) fn new(ticket: u64, dialog: Dialog, session: u64) -> Self {
        let Dialog { id, origin, mut message, kind } = dialog;
        message.truncate(message.floor_char_boundary(2048));
        Self {
            ticket,
            id,
            origin: if origin.is_empty() { "This page says".into() } else { short_line(&origin[..origin.floor_char_boundary(800)]) },
            message,
            submitting: false,
            rejected: false,
            kind: match kind {
                DialogKind::Alert => PageKind::Alert,
                DialogKind::Confirm => PageKind::Confirm,
                DialogKind::Permission => PageKind::Permission { allow_focused: false },
                DialogKind::Prompt(text) => PageKind::Prompt(Box::new(Prompt::new(text, session, false))),
                DialogKind::Login(user) => PageKind::Login(Box::new(Login {
                    user: Prompt::new(user, session, false),
                    password: Prompt::new(String::new(), session, true),
                    password_focused: false,
                })),
                DialogKind::Select(menu) => PageKind::Select(Select::new(menu)),
                DialogKind::File { multiple, take, .. } => PageKind::File { multiple, take, started: false },
            },
        }
    }

    pub(super) fn prompt(&self) -> Option<&Prompt> {
        if self.submitting { return None; }
        match &self.kind {
            PageKind::Prompt(prompt) => Some(prompt),
            PageKind::Login(login) => Some(if login.password_focused { &login.password } else { &login.user }),
            _ => None,
        }
    }

    pub(super) fn prompt_mut(&mut self) -> Option<&mut Prompt> {
        if self.submitting { return None; }
        match &mut self.kind {
            PageKind::Prompt(prompt) => Some(prompt),
            PageKind::Login(login) => Some(if login.password_focused { &mut login.password } else { &mut login.user }),
            _ => None,
        }
    }

    fn waits_for_reply(&self) -> bool {
        matches!(self.kind, PageKind::Login(_) | PageKind::File { .. })
    }

    fn ready(&self) -> bool {
        !self.submitting && match &self.kind {
            PageKind::Prompt(prompt) => prompt.ready(),
            PageKind::Login(login) => login.user.ready() && login.password.ready(),
            PageKind::Select(select) => select.value().is_some(),
            PageKind::File { .. } => false,
            _ => true,
        }
    }

    fn answer(&mut self, accept: bool) -> Option<AnswerValue> {
        if self.submitting || (accept && !self.ready()) {
            return None;
        }
        if !accept && !matches!(self.kind, PageKind::Alert) {
            if let PageKind::Login(login) = &mut self.kind {
                login.password.clear_secret();
            }
            return Some(AnswerValue::Cancel);
        }
        match &mut self.kind {
            PageKind::Alert | PageKind::Confirm | PageKind::Permission { .. } => Some(AnswerValue::Accept),
            PageKind::Prompt(prompt) => prompt.commit_for_answer().then(|| AnswerValue::Text(prompt.input.text().to_owned())),
            PageKind::Login(login) => {
                if !login.user.commit_for_answer() || !login.password.commit_for_answer() {
                    return None;
                }
                Some(AnswerValue::Login {
                    user: login.user.input.text().to_owned(),
                    password: login.password.input.take_secret(),
                })
            }
            PageKind::Select(select) => select.value().map(AnswerValue::Choice),
            PageKind::File { .. } => None,
        }
    }

    fn select_rows(&self, range: Range<usize>, scale: f32, cx: &Context<Viewer>) -> Vec<AnyElement> {
        let PageKind::Select(select) = &self.kind else { return Vec::new() };
        let scaled = |n| px(n * scale);
        range.filter_map(|index| {
            let row = select.rows.get(index)?;
            let text = short_line(&row.label[..row.label.floor_char_boundary(800)]);
            let label = div().flex_1().min_w_0().truncate().child(text);
            let item = if row.choice.is_some() {
                list_row(Some(index) == select.chosen)
                    .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                        if event.click_count == 1 {
                            viewer.choose_browser_option(index, window, cx);
                        }
                        cx.stop_propagation();
                    }))
            } else {
                div().flex_none().flex().items_center().px_2().text_color(rgb(MUTED)).when(row.heading, |item| {
                    item.font_weight(gpui::FontWeight::SEMIBOLD)
                }).when(!row.heading, |item| item.opacity(0.65))
            };
            Some(item.w_full().h(scaled(SELECT_ROW)).text_size(scaled(if row.heading { 12. } else { 13. }))
                .when(row.grouped, |item| item.pl(scaled(20.))).child(label).id(index)
                .when(row.choice.is_some(), |item| item.active(|row| row.bg(rgb(HIGHLIGHT))))
                .into_any_element())
        }).collect()
    }

    fn limit_feedback(&self) -> Option<&'static str> {
        match &self.kind {
            PageKind::Prompt(prompt) if prompt.limit_hit => Some("Prompt text is limited to 16 KiB."),
            PageKind::Login(login) if login.user.limit_hit || login.password.limit_hit => Some("User name and password are each limited to 16 KiB."),
            _ => None,
        }
    }

    pub(super) fn in_tile(&self) -> bool {
        matches!(self.kind, PageKind::Permission { .. } | PageKind::Select(_))
    }

    pub(super) fn select_anchor(&self) -> Option<Option<[i32; 4]>> {
        match &self.kind {
            PageKind::Select(select) => Some(select.anchor),
            _ => None,
        }
    }

    pub(super) fn select_layer(
        &self, anchor: Frame, zoom: f64, chrome: ChromeTextSize, window: &Window, cx: &Context<Viewer>,
    ) -> Option<Div> {
        let PageKind::Select(select) = &self.kind else { return None };
        let scale = zoom.clamp(0.9, 1.6) as f32 * f32::from(chrome.percent()) / 100.;
        let area = window.viewport_size();
        let box_at = select_bounds(anchor, [f64::from(area.width), f64::from(area.height)], [
            f64::from(select.label_width.max(116.) * scale),
            f64::from(select.rows.len().min(SELECT_PAGE) as f32 * SELECT_ROW * scale + SELECT_PAD * 2. + 2.),
        ]);
        let list = uniform_list("browser-select", select.rows.len(),
            cx.processor(move |viewer: &mut Viewer, range: Range<usize>, _, cx| {
                viewer.browsers.dialog().map_or_else(Vec::new, |dialog| dialog.select_rows(range, scale, cx))
            })).size_full().track_scroll(&select.scroll);
        let eat = |_: &MouseDownEvent, _: &mut Window, cx: &mut gpui::App| cx.stop_propagation();
        let panel = style::sheet(div()).absolute().left(px(box_at.x as f32)).top(px(box_at.y as f32))
            .w(px(box_at.w as f32)).h(px(box_at.h as f32)).p(px(SELECT_PAD)).overflow_hidden().occlude()
            .on_mouse_down(MouseButton::Left, eat).on_mouse_down(MouseButton::Middle, eat).on_mouse_down(MouseButton::Right, eat)
            .child(list);
        Some(div().absolute().inset_0().occlude()
            .capture_any_mouse_down(cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                if !box_at.contains(super::xy(event.position)) {
                    viewer.answer_browser_dialog(false, window, cx);
                    viewer.overlay_click = true;
                    cx.stop_propagation();
                }
            })).child(panel))
    }

    pub(super) fn tile_prompt(&self, zoom: f64, cx: &Context<Viewer>) -> Option<Div> {
        let PageKind::Permission { allow_focused } = self.kind else { return None };
        let px = |length| px(length * zoom as f32);
        let choice = |label, allow| {
            button(label, allow_focused == allow, allow)
                .id(("permission-choice", usize::from(allow)))
                .h(px(24.)).px(px(8.)).text_size(px(11.))
                .active(|button| button.bg(rgb(HIGHLIGHT)))
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    viewer.answer_browser_dialog(allow, window, cx);
                    viewer.overlay_click = true;
                }))
        };
        Some(div().absolute().left(px(6.)).right(px(6.)).bottom(px(6.)).h(px(36.))
            .occlude().rounded(px(5.)).bg(rgb(PANEL)).flex().items_center().px(px(6.)).gap(px(5.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().flex_1().min_w_0().text_size(px(11.)).line_height(px(13.))
                .child(div().truncate().child(self.message.clone()))
                .child(div().truncate().text_color(rgb(MUTED)).child(self.origin.clone())))
            .child(choice("Don't Allow", false))
            .child(choice("Allow", true)))
    }

    pub(super) fn render(&self, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let feedback = |text| div().text_size(chrome.px(12.)).text_color(rgb(MUTED)).child(text);
        let actions = div().flex().flex_none().justify_end().gap_2()
            .when(!matches!(self.kind, PageKind::Alert), |row| {
                row.child(dialog_button("Cancel", false, !self.submitting, chrome, cx))
            })
            .when(!matches!(self.kind, PageKind::File { .. }), |row| {
                let label = if matches!(self.kind, PageKind::Login(_)) { "Log In" } else { "OK" };
                row.child(dialog_button(label, true, self.ready(), chrome, cx))
            });
        let panel = div().max_w(chrome.px(440.))
            .child(div().truncate().text_size(chrome.px(15.)).font_weight(gpui::FontWeight::SEMIBOLD).child(self.origin.clone()))
            .child(div().id("browser-dialog-message").min_h_0().max_h(chrome.px(180.)).overflow_y_scroll().text_size(chrome.px(13.)).child(self.message.clone()))
            .when(self.submitting, |panel| panel.child(feedback("Sending…")))
            .when(self.rejected, |panel| panel.child(feedback(match self.kind {
                PageKind::Login(_) => "The page rejected the login response. Check both fields (16 KiB each).",
                PageKind::File { .. } => "The page did not accept those files. Choose files again.",
                _ => unreachable!(),
            })));
        let panel = match &self.kind {
            PageKind::Prompt(prompt) => panel.child(prompt.render(!self.submitting, "", chrome, cx)),
            PageKind::Login(login) => [(&login.user, "User name", false), (&login.password, "Password", true)]
                .into_iter().fold(panel, |panel, (prompt, label, password)| {
                    panel.child(div().flex_none().flex().flex_col().gap_1().child(feedback(label)).child(
                        prompt.render(!self.submitting && password == login.password_focused, label, chrome, cx)
                            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _, window, cx| {
                                cx.stop_propagation();
                                viewer.focus_login(password, window, cx);
                            }))
                    ))
                }),
            PageKind::File { take: Take::Contents, .. } if !self.submitting => panel.child(feedback("Choose files to upload to this page. Up to 8 MiB total.")),
            _ => panel,
        };
        modal(panel.children(self.limit_feedback().map(feedback)).child(actions), 48., cx, |_| {})
    }
}

impl PageDialog {
    pub(super) fn begin_file(&mut self) -> Option<(u64, String, bool, Take)> {
        let PageKind::File { multiple, take, started } = &mut self.kind else { return None };
        if self.submitting || *started {
            return None;
        }
        *started = true;
        Some((self.ticket, self.id.clone(), *multiple, *take))
    }
}

fn dialog_button(label: &'static str, accept: bool, enabled: bool, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
    button(label, accept && enabled, accept && enabled)
        .h(chrome.px(32.))
        .text_size(chrome.px(13.))
        .when(!enabled, |b| b.opacity(0.5).cursor(CursorStyle::Arrow))
        .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            if enabled && event.click_count == 1 {
                viewer.answer_browser_dialog(accept, window, cx);
                viewer.overlay_click = true;
            }
        }))
}

impl Viewer {
    fn answer_browser_dialog(&mut self, accept: bool, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.browsers.dialog_mut().and_then(|dialog| dialog.answer(accept));
        if let Some(value) = value {
            self.submit_browser_answer(value, window, cx);
            self.latch_key();
        } else {
            cx.notify();
        }
    }

    fn submit_browser_answer(&mut self, value: AnswerValue, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.browsers.dialog_mut() else { return };
        let ticket = dialog.ticket;
        let id = if dialog.waits_for_reply() {
            dialog.submitting = true;
            dialog.rejected = false;
            dialog.id.clone()
        } else {
            self.browsers.pop_dialog().unwrap().id
        };
        self.browsers.enqueue(ticket, Input::Answer(Answer { dialog: id, value }));
        self.sync_browser_dialog(window, cx);
    }

    pub(super) fn sync_browser_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.notify_text_input_changed(&self.keyboard);
        cx.notify();
        if let Some((ticket, id, multiple, take)) = self.browsers.dialog_mut().and_then(PageDialog::begin_file) {
            browser_upload::pick(self, ticket, id, multiple, take, window, cx);
        }
    }

    pub(super) fn browser_file_active(&self, ticket: u64, id: &str) -> bool {
        self.browsers.dialog().is_some_and(|dialog| {
            dialog.ticket == ticket && dialog.id == id && !dialog.submitting
                && matches!(dialog.kind, PageKind::File { started: true, .. })
        })
    }

    pub(super) fn browser_files_chosen(
        &mut self, ticket: u64, id: &str, result: Result<Option<AnswerValue>, &'static str>,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        if !self.browser_file_active(ticket, id) {
            return;
        }
        let value = match result {
            Ok(Some(files)) => files,
            Ok(None) => AnswerValue::Cancel,
            Err(reason) => {
                self.browsers.set_notice(ticket, format!("Upload cancelled. {reason}"));
                AnswerValue::Cancel
            }
        };
        self.submit_browser_answer(value, window, cx);
    }

    pub(super) fn browser_dialog_answered(
        &mut self, ticket: u64, id: &str, outcome: AnswerOutcome, window: &mut Window, cx: &mut Context<Self>,
    ) {
        let Some(dialog) = self.browsers.dialog_mut().filter(|dialog| dialog.ticket == ticket && dialog.id == id && dialog.submitting) else { return };
        if outcome == AnswerOutcome::InvalidParams {
            dialog.submitting = false;
            dialog.rejected = true;
            match &mut dialog.kind {
                PageKind::File { started, .. } => *started = false,
                PageKind::Login(login) => login.password_focused = true,
                _ => {}
            }
        } else {
            let upload_failed = outcome == AnswerOutcome::Failed && matches!(dialog.kind, PageKind::File { .. });
            self.browsers.pop_dialog();
            if upload_failed {
                self.browsers.set_notice(ticket, "Upload was not completed. Check the page before trying again.".into());
            }
        }
        self.sync_browser_dialog(window, cx);
    }

    fn focus_login(&mut self, password: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.browsers.dialog_mut()
            && !dialog.submitting
            && let PageKind::Login(login) = &mut dialog.kind
            && login.password_focused != password
        {
            let previous = if login.password_focused { &mut login.password } else { &mut login.user };
            previous.uncompose(true);
            login.password_focused = password;
            window.notify_text_input_changed(&self.keyboard);
            cx.notify();
        }
    }

    fn choose_browser_option(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.browsers.dialog_mut()
            && let PageKind::Select(select) = &mut dialog.kind
            && let Some(choice) = select.rows.get(index).and_then(|row| row.choice)
        {
            self.submit_browser_answer(AnswerValue::Choice(choice), window, cx);
            self.overlay_click = true;
        }
    }

    pub(super) fn browser_dialog_key(&mut self, key: &Keystroke, held: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.browsers.dialog_mut()
            && let PageKind::Permission { allow_focused } = &mut dialog.kind
        {
            cx.stop_propagation();
            if held || key.modifiers.control || key.modifiers.alt || key.modifiers.platform {
                return;
            }
            match key.key.as_str() {
                "tab" | "left" | "right" => {
                    *allow_focused = !*allow_focused;
                    cx.notify();
                }
                "escape" | "enter" | "space" => {
                    let allow = *allow_focused && key.key != "escape";
                    self.answer_browser_dialog(allow, window, cx);
                }
                _ => {}
            }
            return;
        }
        if let Some(key @ ("enter" | "escape")) = shortcut(key) {
            cx.stop_propagation();
            if !held {
                self.answer_browser_dialog(key == "enter", window, cx);
            }
            return;
        }
        if let Some(dialog) = self.browsers.dialog_mut() {
            if key.key == "tab" && !key.modifiers.control && !key.modifiers.alt && !key.modifiers.platform
                && let PageKind::Login(login) = &dialog.kind
            {
                cx.stop_propagation();
                if !held {
                    let password = !login.password_focused;
                    self.focus_login(password, window, cx);
                }
                return;
            }
            if let PageKind::Select(select) = &mut dialog.kind {
                cx.stop_propagation();
                if !key.modifiers.control && !key.modifiers.platform && !key.modifiers.alt
                    && select.key(key.key_char.as_deref().unwrap_or(&key.key))
                {
                    cx.notify();
                }
                return;
            }
        }
        let Some(prompt) = self.browsers.dialog_mut().and_then(PageDialog::prompt_mut) else {
            cx.stop_propagation();
            return;
        };
        let Some(action) = prompt.input.key(key) else { return };
        cx.stop_propagation();
        let session = prompt.session;
        match action {
            Key::Kept => return,
            Key::Edit(edit) => {
                if prompt.secret && let Some(id) = prompt.secret_paste.take() {
                    clipboard::forget(id);
                }
                if matches!(edit, Edit::Erase(_)) { prompt.limit_hit = false; }
                if !prompt.composition.unmark() || !matches!(edit, Edit::Erase(_)) {
                    prompt.waiting.edit(&mut prompt.input, edit);
                }
                window.notify_text_input_changed(&self.keyboard);
            }
            Key::Copy | Key::Cut if prompt.secret => return,
            Key::Copy => clipboard::write(cx, prompt.input.selected().into()).detach(),
            Key::Cut => {
                prompt.composition.unmark();
                let text = prompt.input.selected().into();
                let id = prompt.waiting.cut(&mut prompt.input);
                Self::cut(window, cx, text, move |viewer, lost, _, _| viewer.browser_prompt_paste(session, id, lost));
            }
            Key::Paste => {
                prompt.composition.unmark();
                let secret = prompt.secret;
                let id = if secret {
                    if prompt.secret_paste.is_some() { return; }
                    let id = clipboard_request_id();
                    prompt.secret_paste = Some(id);
                    id
                } else {
                    prompt.waiting.paste(&mut prompt.input)
                };
                let read = clipboard::text(cx, session, id);
                if secret {
                    let read = cx.background_executor().spawn(async move {
                        let Some(text) = read.await.map(Pasted::into_line) else { return Ok(None) };
                        if text.len() > PROMPT_BYTES {
                            drop(Secret::new(text));
                            return Err(());
                        }
                        let text = if text.capacity() > PROMPT_BYTES {
                            let line = text.clone();
                            drop(Secret::new(text));
                            line
                        } else {
                            text
                        };
                        Ok(Some(Secret::new(text)))
                    });
                    cx.spawn(async move |this, cx| {
                        let text = read.await;
                        let _ = this.update(cx, |viewer, cx| {
                            if viewer.browser_secret_paste(session, id, text) { cx.notify(); }
                        });
                    }).detach();
                } else {
                    cx.spawn(async move |this, cx| {
                        let text = read.await.map(Pasted::into_line);
                        let _ = this.update(cx, |viewer, cx| {
                            if viewer.browser_prompt_paste(session, id, text) { cx.notify(); }
                        });
                    }).detach();
                }
            }
        }
        cx.notify();
    }

    fn browser_secret_paste(&mut self, session: u64, id: u64, text: Result<Option<Secret>, ()>) -> bool {
        let Some(dialog) = self.browsers.dialog_mut().filter(|dialog| !dialog.submitting) else { return false };
        let PageKind::Login(login) = &mut dialog.kind else { return false };
        let prompt = &mut login.password;
        if prompt.session != session || prompt.secret_paste != Some(id) { return false; }
        prompt.secret_paste = None;
        match text {
            Ok(Some(text)) => prompt.limit_hit = !prompt.input.insert_secret(None, text.as_str()),
            Err(()) => prompt.limit_hit = true,
            Ok(None) => {}
        }
        true
    }

    fn browser_prompt_paste(&mut self, session: u64, id: u64, text: Option<String>) -> bool {
        let Some(dialog) = self.browsers.dialog_mut().filter(|dialog| !dialog.submitting) else { return false };
        let prompt = match &mut dialog.kind {
            PageKind::Prompt(prompt) => prompt.as_mut(),
            PageKind::Login(login) => &mut login.user,
            _ => return false,
        };
        if prompt.session != session || !prompt.waiting.holds(id) { return false; }
        prompt.paste(id, text);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialog(kind: DialogKind) -> Dialog {
        Dialog { id: "dlg_test".into(), origin: String::new(), message: String::new(), kind }
    }

    #[test]
    fn page_answers_keep_kind_specific_values_and_commit_unicode() {
        for (kind, accept, expected) in [
            (DialogKind::Alert, false, true),
            (DialogKind::Confirm, false, false),
            (DialogKind::Confirm, true, true),
            (DialogKind::Prompt("do not send".into()), false, false),
        ] {
            let answer = PageDialog::new(1, dialog(kind), 1).answer(accept).unwrap();
            assert!(matches!(answer, AnswerValue::Accept | AnswerValue::Cancel));
            assert_eq!(!matches!(answer, AnswerValue::Cancel), expected);
        }
        let mut prompt = PageDialog::new(1, dialog(DialogKind::Prompt("a🦀b".into())), 1);
        assert!(prompt.prompt_mut().unwrap().commit(Some(1..3), "画"));
        assert!(matches!(prompt.answer(true), Some(AnswerValue::Text(text)) if text == "a画b"));
        let mut empty = PageDialog::new(1, dialog(DialogKind::Prompt(String::new())), 1);
        assert!(matches!(empty.answer(true), Some(AnswerValue::Text(text)) if text.is_empty()));
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "browser_dialog_tests.rs"]
mod journeys;
