//! What the parts of the shell share: corners, floating surfaces, and controls.
//!
//! Text is 11 px for what only qualifies something, 12 px in a control, 13 px to read and along the
//! bottom of the window, and 15 px for a question or a dialog's title; medium or semibold is for a
//! title alone. Spaces are 4, 8, 12, 16 and 24 px.
use super::{ChromeTextSize, icons::Icon};
use crate::palette::{self, FLOATING, HAIRLINE, HIGHLIGHT, INK, MUTED, rgb};
use gpui::{BoxShadow, Div, ElementId, Pixels, Stateful, div, hsla, prelude::*, px};

/// A control's corner: a button, a field, a row of a menu.
pub(super) fn control() -> Pixels {
    px(palette::corners() * 0.75)
}

/// The space between a floating surface's edge and the controls in it.
pub(super) const INSET: f32 = 4.;
/// Corners share a center: what holds a control rounds by the control's corner and the space between.
fn float() -> Pixels {
    let control = control();
    if control > px(0.) { control + px(INSET) } else { control }
}

/// Soft, from above, and deeper on a dark board, where a light one would not show.
fn shadows() -> Vec<BoxShadow> {
    let [far, near] = if palette::light() { [0.12, 0.08] } else { [0.5, 0.4] };
    [(12., 20., far), (2., 4., near)].map(|(down, blur, alpha)| {
        BoxShadow::new(px(0.), px(down), hsla(0., 0., 0., alpha)).blur_radius(px(blur))
    }).into()
}

/// The surface of what floats over the board.
pub(super) fn floating(item: Div) -> Div {
    item.rounded(float()).border_1().border_color(rgb(HAIRLINE)).bg(rgb(FLOATING)).text_color(rgb(INK)).shadow(shadows())
}

/// A square button of `side` that is only its icon, lit while `on`.
pub(super) fn icon_button(id: impl Into<ElementId>, icon: Icon, on: bool, side: f32, chrome: ChromeTextSize) -> Stateful<Div> {
    div().id(id).flex_none().size(chrome.px(side)).flex().items_center().justify_center().rounded(control()).cursor_pointer()
        .when(on, |button| button.bg(rgb(HIGHLIGHT)))
        .hover(|button| button.bg(rgb(HIGHLIGHT)))
        .active(|button| button.opacity(0.7))
        .child(icon.draw(chrome.px(16.), if on { INK } else { MUTED }))
}
