//! A question over the board before something ends that no undo brings back: running work, or a board
//! that others have open. Cancel is ready, so that Enter alone ends nothing.

use super::{ChromeTextSize, SCRIM, Viewer, connect, style};
use crate::palette::{ERROR, MUTED, rgb, tint};
use gpui::{Context, Div, Keystroke, Modifiers, MouseButton, MouseDownEvent, SharedString, Window, div, prelude::*};
use smol::channel::{self, Receiver, Sender};

/// The chord that agrees whichever button is focused: what removes things elsewhere.
const AGREE: &str = if cfg!(target_os = "macos") { "⌘⌫" } else { "Ctrl+Backspace" };

pub(super) struct Confirmation {
    title: SharedString,
    pub(super) detail: SharedString,
    go: &'static str,
    /// Hears of a yes. A no closes it.
    response: Sender<()>,
    agreeing: bool,
    /// The terminal that had the keys, which has them again after a no.
    from: Option<String>,
}

impl Confirmation {
    pub(super) fn sheet(&self, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let choice = |label: SharedString, agree: bool| {
            connect::button(label, self.agreeing == agree, agree)
                .text_size(chrome.px(13.))
                .when(agree, |button| button.bg(rgb(ERROR)).when(!self.agreeing, |button| button.border_color(rgb(ERROR))))
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if event.click_count == 1 {
                        viewer.answer_confirmation(agree);
                        viewer.overlay_click = true;
                        cx.notify();
                    }
                }))
        };
        div().absolute().inset_0().occlude()
            .flex().items_center().justify_center().px_3().bg(tint(0, SCRIM))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().w_full().max_w(chrome.px(420.)).flex().flex_col().gap_2().p_3()
                .map(style::sheet)
                .text_size(chrome.px(13.))
                .child(div().text_size(chrome.px(15.)).font_weight(gpui::FontWeight::SEMIBOLD).child(self.title.clone()))
                .child(div().min_w_0().text_color(rgb(MUTED)).child(self.detail.clone()))
                .child(div().pt_2().flex().justify_end().gap_2()
                    .child(choice("Cancel".into(), false))
                    .child(choice(self.go.into(), true).gap_2()
                        .child(div().text_size(chrome.px(11.)).opacity(0.7).child(AGREE)))))
    }
}

impl Viewer {
    /// Asks before `go`. What comes back hears of a yes, and closes on a no.
    pub(super) fn ask_first(
        &mut self, title: impl Into<SharedString>, detail: impl Into<SharedString>, go: &'static str,
        window: &mut Window, cx: &mut Context<Self>,
    ) -> Receiver<()> {
        let from = self.terminals.typing().map(str::to_owned);
        let (response, answer) = channel::bounded(1);
        self.leave_tile(window, cx);
        self.confirmation = Some(Confirmation {
            title: title.into(), detail: detail.into(), go, response, agreeing: false, from,
        });
        cx.notify();
        answer
    }

    pub(super) fn answer_confirmation(&mut self, agree: bool) {
        let Some(asked) = self.confirmation.take() else { return };
        if agree {
            let _ = asked.response.try_send(());
        } else if let Some(id) = asked.from
            && self.selection.single() == Some(&id)
            && self.scene.as_ref().is_some_and(|scene| scene.terminal(&id).is_some())
        {
            self.terminals.focus(id);
        }
    }

    /// Whether `key` answered the question, or moved between its buttons.
    pub(super) fn confirmation_key(&mut self, key: &Keystroke, cx: &Context<Self>) -> bool {
        let Some(asked) = &mut self.confirmation else { return false };
        let m = key.modifiers;
        if key.key == "backspace" && m == Modifiers::secondary_key(cx) {
            self.answer_confirmation(true);
            return true;
        }
        if m.control || m.alt || m.platform {
            return false;
        }
        match (key.key.as_str(), m.shift) {
            ("tab", _) | ("left" | "right", false) => asked.agreeing = !asked.agreeing,
            ("escape", false) => self.answer_confirmation(false),
            ("enter" | "space", false) => {
                let agree = asked.agreeing;
                self.answer_confirmation(agree);
            }
            _ => return false,
        }
        true
    }
}
