//! What the parts of the shell share: corners, floating surfaces, and controls.
//!
//! Text is 11 px for what only qualifies something, 12 px in a control, 13 px to read and along the
//! bottom of the window, and 15 px for a question or a dialog's title; medium or semibold is for a
//! title alone. Spaces are 4, 8, 12, 16 and 24 px.
use super::{ChromeTextSize, ZoomText, icons::Icon};
use crate::palette::{self, FLOATING, HAIRLINE, HIGHLIGHT, INK, MUTED, PANEL, SELECTED_TEXT, rgb};
use crate::settings;
use gpui::{
    AnyView, App, BoxShadow, Context, Div, ElementId, Pixels, SharedString, Stateful, Window, div, hsla, prelude::*, px,
};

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

fn near_shadow(light: bool) -> BoxShadow {
    let alpha = if light { 0.08 } else { 0.4 };
    BoxShadow::new(px(0.), px(2.), hsla(0., 0., 0., alpha)).blur_radius(px(4.))
}

/// Soft, from above, and deeper on a dark board, where a light one would not show.
fn shadows() -> Vec<BoxShadow> {
    let light = palette::light();
    let alpha = if light { 0.12 } else { 0.5 };
    vec![BoxShadow::new(px(0.), px(12.), hsla(0., 0., 0., alpha)).blur_radius(px(20.)), near_shadow(light)]
}

fn floating_surface(item: Div) -> Div {
    item.rounded(float()).border_1().border_color(rgb(HAIRLINE)).bg(rgb(FLOATING)).text_color(rgb(INK))
}

/// The surface of what floats over the board.
pub(super) fn floating(item: Div) -> Div {
    floating_surface(item).shadow(shadows())
}

/// A toolbar sits close to what it controls, even over a white page on a dark board.
pub(super) fn floating_bar(item: Div) -> Div {
    floating_surface(item).shadow(vec![near_shadow(palette::light())])
}

/// The Find bars over single tiles keep their controls at 100% when there is room.
pub(super) struct TileFindBar {
    pub(super) zoom: f32,
    width: f32,
}

impl TileFindBar {
    const MARGIN: f32 = 8.;

    pub(super) fn new(width: f64, zoom: f64) -> Self {
        let width = width as f32;
        let zoom = (zoom as f32).max(1.).min(width / (150. + 2. * Self::MARGIN));
        Self { zoom, width: (width - 2. * Self::MARGIN * zoom).min(300. * zoom) }
    }

    pub(super) fn height(&self) -> Pixels {
        px(30. * self.zoom)
    }

    pub(super) fn surface(&self) -> Div {
        let size = |at| px(at * self.zoom);
        floating_bar(div()).occlude().absolute().right(size(Self::MARGIN)).w(px(self.width)).h(self.height())
            .rounded(size(6.)).pl(size(10.)).pr(size(4.)).flex().items_center()
            .font_family(settings::ui_font()).text_size(size(12.)).line_height(size(16.))
    }

    pub(super) fn field(&self, query: &str, replace: bool) -> Div {
        let long = (158. + query.chars().count() as f32 * 7.2) * self.zoom > self.width;
        let field = div().flex_1().min_w_0().overflow_hidden().flex().items_center()
            .when(long, |field| field.justify_end()).font_family(settings::mono());
        if query.is_empty() {
            field.child("▏").child(div().text_color(rgb(MUTED)).child(ZoomText::new("Find", self.zoom)))
        } else {
            field.child(div().flex_none().when(replace, |text| text.bg(rgb(SELECTED_TEXT)))
                .child(ZoomText::new(query.to_owned(), self.zoom)))
                .when(!replace, |field| field.child("▏"))
        }
    }

    pub(super) fn count(&self, text: impl Into<SharedString>) -> Div {
        div().flex_none().px(px(6. * self.zoom)).text_color(rgb(MUTED)).child(ZoomText::new(text, self.zoom))
    }
}

#[cfg(test)]
#[test]
fn tile_find_stays_full_size_until_its_tile_is_too_narrow() {
    let at = |width| TileFindBar::new(width, 0.69);
    assert_eq!(at(690.).height(), px(30.));
    assert_eq!(at(240.).height(), px(30.));
    let narrow = at(100.);
    assert!(narrow.height() < px(30.));
    assert!(narrow.width + 2. * TileFindBar::MARGIN * narrow.zoom <= 100. + f32::EPSILON);
}

/// Between the edge of a menu or a dialog, with its line, and what is in it.
pub(super) const ROOM: f32 = 6.;

/// The surface of a menu or a dialog, which is large enough for a rounder corner.
pub(super) fn sheet(item: Div) -> Div {
    let control = control();
    floating(item).rounded(if control > px(0.) { control + px(ROOM) } else { control })
}

/// What holds a few choices beside each other.
pub(super) fn well() -> Div {
    div().flex().items_center().p(px(2.)).gap(px(2.)).rounded(control() + px(1.)).border_1().border_color(rgb(HAIRLINE)).bg(rgb(PANEL))
}

/// One of the choices in a [`well`], and whether it is the one that is on.
pub(super) fn choice(on: bool, chrome: ChromeTextSize) -> Div {
    div().px(px(10.)).h(chrome.px(24.)).flex().items_center().justify_center().rounded((control() - px(1.)).max(px(0.))).cursor_pointer()
        .text_size(chrome.px(12.)).text_color(rgb(if on { INK } else { MUTED }))
        .when(on, |one| one.bg(rgb(HIGHLIGHT)))
        .hover(|one| one.text_color(rgb(INK)))
}

/// A key to press, as a key looks.
pub(super) fn key(name: impl Into<SharedString>, chrome: ChromeTextSize) -> Div {
    div().flex_none().h(chrome.px(20.)).px(px(6.)).flex().items_center().rounded(px(4.)).border_1().border_color(rgb(HAIRLINE))
        .text_size(chrome.px(11.)).text_color(rgb(MUTED)).child(name.into())
}

/// A tooltip that holds `text`.
pub(super) fn bubble(text: impl IntoElement, size: Pixels) -> Div {
    // GPUI puts it at the pointer's tip: this is clear of the pointer, and of the bar or the button below that.
    div().pt(px(22.)).pb(px(18.)).child(
        floating(div()).font_family(settings::ui_font()).rounded(control()).px_2().py(px(5.)).max_w(px(480.)).text_size(size).child(text),
    )
}

/// What a control does, and the key that does it as well.
pub(super) struct Tip {
    pub does: SharedString,
    pub key: Option<SharedString>,
    pub chrome: ChromeTextSize,
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let text = div().flex().gap_2().child(div().min_w_0().child(self.does.clone()))
            .children(self.key.clone().map(|key| div().flex_none().text_color(rgb(MUTED)).child(key)));
        bubble(text, self.chrome.px(12.))
    }
}

pub(super) fn tip(
    does: impl Into<SharedString>, key: Option<SharedString>, chrome: ChromeTextSize,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let does = does.into();
    move |_, cx| cx.new(|_| Tip { does: does.clone(), key: key.clone(), chrome }).into()
}

/// A square button of `side` that is only its icon, lit while `on`.
pub(super) fn icon_button(id: impl Into<ElementId>, icon: Icon, on: bool, side: f32, chrome: ChromeTextSize) -> Stateful<Div> {
    div().id(id).flex_none().size(chrome.px(side)).flex().items_center().justify_center().rounded(control()).cursor_pointer()
        .when(on, |button| button.bg(rgb(HIGHLIGHT)))
        .hover(|button| button.bg(rgb(HIGHLIGHT)))
        .active(|button| button.opacity(0.7))
        .child(icon.draw(chrome.px(16.), if on { INK } else { MUTED }))
}
