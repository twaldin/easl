//! The frame that every tile has: its title bar, and the ring round a selected one.
//!
//! A title bar says what the tile is and how it does at the left, and more about it, quietly, at the
//! right. The cross is always at its end. The other controls lie over the words while the pointer is
//! there, so that nothing moves.
use super::{
    CardText, DETAIL, Handle, Viewer, ZoomText, drawing_toolbar::Tip, icons::{self, Icon}, pixels, terminal_view,
};
use crate::palette::{ACCENT, HEADER, HIGHLIGHT, MUTED, rgb};
use easl_desktop::{BoardObject, Frame, Kind, ShapeKind};
use gpui::{AnyElement, Context, Div, Pixels, SharedString, Stateful, div, prelude::*, px, relative};
use std::borrow::Cow;

/// How far the marks at the left and the words at the right are from the tile's edge, at 100%.
pub(super) const LEFT: f32 = 6.;
pub(super) const RIGHT: f32 = 10.;
/// Between the mark and the title, and between the title and the words.
pub(super) const GAP: f32 = 6.;
/// The side of a control, at 100%: as far from the bar's end as from its top and bottom.
pub(super) const CONTROL: f32 = 20.;
pub(super) const INSET: f32 = 3.;

/// Whether the bar of a tile `wide` at 100% has the cross at all times: not where it takes from a short title.
pub(super) fn crossed(wide: f64) -> bool {
    wide >= 200.
}

/// How far the words at the right are from the tile's edge, at 100%.
pub(super) fn end(crossed: bool) -> f32 {
    if crossed { INSET + CONTROL + INSET } else { RIGHT }
}

/// How much of the title, at 100%, the words at the right leave it, or else they are not there, and the most of
/// the bar that they take.
pub(super) const TITLE: f32 = 48.;
pub(super) const SAYS: f32 = 0.6;

/// What a title bar has beside its words.
#[derive(Default)]
pub(super) struct Controls {
    /// What the contents are zoomed to, after the title. It keeps its place while the pointer is in the bar.
    pub(super) level: Option<Div>,
    /// What lies over the words while the pointer is in the bar.
    over: Option<Div>,
    pub(super) cross: Option<Stateful<Div>>,
}

/// What stands before the title of `object`: how its agent does, or what kind of tile it is.
pub(super) fn mark(object: &BoardObject, terminal: Option<&terminal_view::Card<'_>>) -> (Icon, u32) {
    let icon = match &object.kind {
        Kind::Terminal => return terminal_view::mark(object, terminal),
        Kind::Browser => icons::GLOBE,
        Kind::Html => icons::PAGE,
        Kind::Code => icons::CODE,
        Kind::Changes => icons::CHANGES,
        Kind::Image => icons::IMAGE,
        Kind::Video => icons::VIDEO,
        Kind::Diagram => icons::DIAGRAM,
        Kind::Question => icons::QUESTION,
        Kind::Group => icons::GROUP,
        Kind::Arrow => icons::ARROW,
        Kind::Shape => match object.shape().map(|shape| shape.kind) {
            Some(ShapeKind::Ellipse) => icons::ELLIPSE,
            Some(ShapeKind::Text) => icons::TEXT,
            Some(ShapeKind::Ink) => icons::DRAW,
            _ => icons::RECTANGLE,
        },
        _ => icons::NOTE,
    };
    (icon, MUTED)
}

/// What the title bar of `object` calls it, `shown` where its title says what it shows.
pub(super) fn name<'a>(object: &'a BoardObject, shown: Option<&str>) -> Cow<'a, str> {
    match shown {
        Some(title) => Cow::Owned(title.to_owned()),
        None => object.title().into(),
    }
}

/// A title bar of `height` with its `title`, and the `words` at its right.
pub(super) fn bar(
    (icon, color): (Icon, u32), title: Div, words: Option<AnyElement>, controls: Controls, text: &CardText, height: Pixels,
) -> Div {
    let zoomed = |length: f32| px(length * text.zoom);
    let line = height - px(1.);
    let over = INSET + if controls.cross.is_some() { CONTROL } else { 0. };
    div()
        .relative()
        .h(height)
        .pl(zoomed(LEFT))
        .pr(zoomed(end(controls.cross.is_some())))
        .flex()
        .items_center()
        // Words with too little room beside the title go to the next line, which does not show.
        .flex_wrap()
        .content_start()
        .overflow_hidden()
        // Text of every size has the middle of its capitals in the middle of the bar, above its rule.
        .line_height(line)
        .pb(px(1.))
        .child(icon.draw(text.title.0 * (14. / 13.), color).mr(zoomed(GAP)))
        .child(
            div().flex_1().flex_basis(zoomed(TITLE)).min_w_0().h(line).flex().items_center().gap(zoomed(GAP))
                .child(title.min_w_0()).children(controls.level),
        )
        .children(words.map(|words| div().flex_none().h(line).flex().items_center().pl(zoomed(GAP)).max_w(relative(SAYS)).child(words)))
        .children(controls.over.map(|controls| controls.absolute().top_0().right(zoomed(over)).h(line).pl(zoomed(GAP)).bg(rgb(HEADER))))
        .children(controls.cross.map(|cross| div().absolute().top_0().right(zoomed(INSET)).h(line).flex().items_center().child(cross)))
}

/// A square control of a title bar.
pub(super) fn control(id: SharedString, icon: Icon, tip: SharedString, scale: f32, tip_size: Pixels) -> Stateful<Div> {
    let side = px(CONTROL * scale);
    div().id(id).size(side).flex_none().flex().items_center().justify_center().rounded(px(4. * scale)).cursor_pointer()
        .hover(|control| control.bg(rgb(HIGHLIGHT)))
        .child(icon.draw(side * 0.7, MUTED))
        .tooltip(move |_, cx| cx.new(|_| Tip(tip.clone(), tip_size)).into())
}

/// The ring round a selected tile at `frame`, whose corners are rounded by `radius`: over its edge
/// and 1 px out, so that it has one corner with both.
pub(super) fn ring(frame: Frame, radius: f64, color: u32) -> Div {
    div()
        .absolute()
        .left(pixels(frame.x - 1.))
        .top(pixels(frame.y - 1.))
        .w(pixels(frame.w + 2.))
        .h(pixels(frame.h + 2.))
        .rounded(pixels(if radius > 0. { radius + 1. } else { 0. }))
        .border_2()
        .border_color(rgb(color))
}

/// The handles at the corners of the selected tile at `frame`, over its ring and under what covers it. A side
/// resizes as well, which the pointer says there.
pub(super) fn handles(frame: Frame) -> impl Iterator<Item = AnyElement> {
    Handle::points(frame).filter(|(handle, _)| handle.corner()).map(|(_, [x, y])| {
        div()
            .absolute()
            .left(pixels(x.round() - 4.))
            .top(pixels(y.round() - 4.))
            .size(px(8.))
            .rounded(px(2.))
            .bg(gpui::white())
            .border_1()
            .border_color(rgb(ACCENT))
            .into_any_element()
    })
}

impl Viewer {
    /// The controls of the title bar of `object`: its zoom, Restart, and the cross.
    pub(super) fn tile_controls(
        &self, object: &BoardObject, terminal: Option<&terminal_view::Card<'_>>, frame: Frame, zoom: f64, cx: &Context<Self>,
    ) -> Controls {
        let hovered = self.on_title(object, zoom);
        let scale = zoom as f32;
        let level = self.shown_zoom(object, frame.w / zoom).map(|percent| {
            div().flex_none().text_size(self.chrome_text().px(DETAIL) * scale).text_color(rgb(MUTED)).when(hovered, |level| level.invisible())
                .child(ZoomText::new(format!("{percent}%"), scale))
        });
        let wide = frame.w / zoom;
        let cross = || self.cross(&object.id, scale, cx);
        let crossed = !self.hide_board_chrome && crossed(wide);
        let over = hovered.then(|| {
            let restarts = object.kind == Kind::Terminal && !terminal.is_some_and(|card| card.restarting);
            div().flex().items_center()
                .children(self.zoom_control(object, frame, zoom, cx))
                .children(restarts.then(|| self.restart(&object.id, scale, cx)))
                // Not over the whole of a small tile's title.
                .children((!crossed && wide >= 110.).then(cross))
        });
        Controls { level, over, cross: crossed.then(cross) }
    }
}
