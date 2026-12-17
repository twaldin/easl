use super::{Viewer, browser_tiles::PROMPT_BYTES, connect::button, field, modal, short_line, shortcut};
use crate::answering::Pasted;
use crate::clipboard;
use crate::palette::MUTED;
use crate::text_input::{Composition, Edit, Key, LINE, TextInput, Waiting};
use easl_desktop::browser_surface::{Answer, Dialog, DialogKind, Input};
use gpui::{Context, CursorStyle, Div, Keystroke, MouseButton, MouseDownEvent, Window, div, prelude::*, px, rgb};
use std::ops::Range;

pub(super) struct PageDialog {
    pub(super) ticket: u64,
    pub(super) id: String,
    origin: String,
    message: String,
    kind: PageKind,
}

enum PageKind {
    Alert,
    Confirm,
    Prompt(Prompt),
}

pub(super) struct Prompt {
    pub(super) input: TextInput,
    pub(super) composition: Composition,
    waiting: Waiting<TextInput>,
    limit_hit: bool,
    session: u64,
}

impl Drop for Prompt {
    fn drop(&mut self) {
        if !self.waiting.is_empty() {
            clipboard::abandon(self.session);
        }
    }
}

impl Prompt {
    pub(super) fn commit(&mut self, range: Option<Range<usize>>, text: &str) -> bool {
        let was_limited = self.limit_hit;
        let changed = self.composition.try_commit(&mut self.input, range, text, |input, at, text| {
            self.waiting.type_text(input, at, text).is_some()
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
        self.limit_hit = !self.composition.try_accept(|at, text| {
            self.waiting.type_text(&mut self.input, at, text).is_some()
        });
        !self.limit_hit
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn limit_hit(&self) -> bool {
        self.limit_hit
    }

    fn paste(&mut self, id: u64, text: Option<String>) {
        let mut keep = self.composition.held();
        self.waiting.came(&mut self.input, id, text, keep.as_mut_slice());
        self.composition.moved(&self.input, keep);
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
            kind: match kind {
                DialogKind::Alert => PageKind::Alert,
                DialogKind::Confirm => PageKind::Confirm,
                DialogKind::Prompt(text) => PageKind::Prompt(Prompt {
                    input: TextInput::limited(text, LINE, PROMPT_BYTES),
                    composition: Composition::default(),
                    waiting: Waiting::default(),
                    limit_hit: false,
                    session,
                }),
            },
        }
    }

    pub(super) fn prompt(&self) -> Option<&Prompt> {
        let PageKind::Prompt(prompt) = &self.kind else { return None };
        Some(prompt)
    }

    pub(super) fn prompt_mut(&mut self) -> Option<&mut Prompt> {
        let PageKind::Prompt(prompt) = &mut self.kind else { return None };
        Some(prompt)
    }

    fn ready(&self) -> bool {
        self.prompt().is_none_or(|prompt| prompt.waiting.is_empty())
    }

    fn answer(self, accept: bool) -> Answer {
        let accept = accept || matches!(self.kind, PageKind::Alert);
        let text = if accept && let PageKind::Prompt(prompt) = self.kind {
            Some(prompt.input.text().to_owned())
        } else {
            None
        };
        Answer { dialog: self.id, accept, text }
    }

    pub(super) fn render(&self, cx: &Context<Viewer>) -> Div {
        let actions = div()
            .flex()
            .justify_end()
            .gap_2()
            .when(!matches!(self.kind, PageKind::Alert), |row| {
                row.child(dialog_button("Cancel", false, true, cx))
            })
            .child(dialog_button("OK", true, self.ready(), cx));
        let panel = div()
            .max_w(px(440.))
            .child(div().truncate().child(self.origin.clone()))
            .child(div().id("browser-dialog-message").max_h(px(180.)).overflow_y_scroll().text_size(px(13.)).child(self.message.clone()))
            .children(self.prompt().map(|prompt| {
                field(&prompt.input, prompt.composition.composing(), "", cx).cursor(CursorStyle::IBeam)
            }))
            .when(self.prompt().is_some_and(|prompt| prompt.limit_hit), |panel| {
                panel.child(div().text_size(px(12.)).text_color(rgb(MUTED)).child("Prompt text is limited to 16 KiB."))
            })
            .child(actions);
        modal(panel, 48., cx, |_| {})
    }
}

fn dialog_button(label: &'static str, accept: bool, enabled: bool, cx: &Context<Viewer>) -> Div {
    button(label, accept && enabled, accept && enabled)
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
        let Some(dialog) = self.browsers.dialog_mut() else { return };
        if accept {
            if !dialog.ready() {
                return;
            }
            if let Some(prompt) = dialog.prompt_mut() && !prompt.commit_for_answer() {
                cx.notify();
                return;
            }
        }
        let Some(dialog) = self.browsers.pop_dialog() else { return };
        self.browsers.enqueue(dialog.ticket, Input::Answer(dialog.answer(accept)));
        self.latch_key();
        window.notify_text_input_changed(&self.keyboard);
        cx.notify();
    }

    pub(super) fn browser_dialog_key(&mut self, key: &Keystroke, held: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key @ ("enter" | "escape")) = shortcut(key) {
            cx.stop_propagation();
            if !held {
                self.answer_browser_dialog(key == "enter", window, cx);
            }
            return;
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
                if !prompt.composition.unmark() || !matches!(edit, Edit::Erase(_)) {
                    prompt.waiting.edit(&mut prompt.input, edit);
                }
                window.notify_text_input_changed(&self.keyboard);
            }
            Key::Copy => clipboard::write(cx, prompt.input.selected().into()).detach(),
            Key::Cut => {
                prompt.composition.unmark();
                let text = prompt.input.selected().into();
                let id = prompt.waiting.cut(&mut prompt.input);
                Self::cut(window, cx, text, move |viewer, lost, _, _| viewer.browser_prompt_paste(session, id, lost));
            }
            Key::Paste => {
                prompt.composition.unmark();
                let id = prompt.waiting.paste(&mut prompt.input);
                let read = clipboard::text(cx, session, id);
                cx.spawn(async move |this, cx| {
                    let text = read.await.map(Pasted::into_line);
                    let _ = this.update(cx, |viewer, cx| {
                        if viewer.browser_prompt_paste(session, id, text) {
                            cx.notify();
                        }
                    });
                }).detach();
            }
        }
        cx.notify();
    }

    fn browser_prompt_paste(&mut self, session: u64, id: u64, text: Option<String>) -> bool {
        let Some(prompt) = self.browsers.dialog_mut().and_then(PageDialog::prompt_mut)
            .filter(|prompt| prompt.session == session) else { return false };
        prompt.paste(id, text);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_answers_keep_kind_specific_values_and_commit_unicode() {
        let dialog = |kind| PageDialog::new(1, Dialog {
            id: "dlg_test".into(), origin: String::new(), message: String::new(), kind,
        }, 1);
        for (kind, accept, expected) in [
            (DialogKind::Alert, false, true),
            (DialogKind::Confirm, false, false),
            (DialogKind::Confirm, true, true),
            (DialogKind::Prompt("do not send".into()), false, false),
        ] {
            let answer = dialog(kind).answer(accept);
            assert_eq!(answer.accept, expected);
            assert_eq!(answer.text, None);
        }
        let mut prompt = dialog(DialogKind::Prompt("a🦀b".into()));
        assert!(prompt.prompt_mut().unwrap().commit(Some(1..3), "画"));
        assert_eq!(prompt.answer(true).text.as_deref(), Some("a画b"));
        assert_eq!(dialog(DialogKind::Prompt(String::new())).answer(true).text.as_deref(), Some(""));
    }
}
