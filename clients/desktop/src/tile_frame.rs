//! The frame that every tile has: its title bar, and the ring round a selected one.
//!
//! A title bar says what the tile is and how it does at the left, and more about it, quietly, at the
//! right. Its controls lie over the right end while the pointer is there, so that nothing moves.
use super::{
    CardText, Viewer, drawing_toolbar::Tip, icons::{self, Icon}, pixels, terminal_view,
};
use crate::palette::{HEADER, HIGHLIGHT, MUTED, rgb};
use easl_desktop::{BoardObject, Frame, Kind};
use gpui::{AnyElement, Context, Div, Pixels, SharedString, Stateful, div, prelude::*, px};
use std::borrow::Cow;

/// How far the marks at the left and the words at the right are from the tile's edge, at 100%.
pub(super) const LEFT: f32 = 6.;
pub(super) const RIGHT: f32 = 10.;
/// Between the mark and the title, and between the title and the words.
pub(super) const GAP: f32 = 6.;
/// The side of a control, at 100%: as far from the bar's end as from its top and bottom.
pub(super) const CONTROL: f32 = 20.;
pub(super) const INSET: f32 = 3.;

/// What lies over the right end of a title bar, and how much of that it takes also while the
/// pointer is elsewhere.
pub(super) struct Controls {
    element: Div,
    pub(super) kept: Pixels,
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
        _ => icons::NOTE,
    };
    (icon, MUTED)
}

/// What the title bar of `object` calls it, `followed` for one that shows the file an agent is at.
pub(super) fn name<'a>(object: &'a BoardObject, followed: Option<&str>) -> Cow<'a, str> {
    match followed {
        Some(title) => Cow::Owned(title.to_owned()),
        None => object.own_title().unwrap_or_else(|| kind_name(&object.kind)).into(),
    }
}

/// What a tile without a title is called.
fn kind_name(kind: &Kind) -> &str {
    match kind {
        Kind::Terminal => "Terminal",
        Kind::Browser => "Browser",
        Kind::Code => "Code",
        Kind::Note => "Note",
        Kind::Html => "Page",
        Kind::Changes => "Changes",
        Kind::Image => "Image",
        Kind::Video => "Video",
        Kind::Diagram => "Diagram",
        Kind::Question => "Question",
        kind => kind.as_str(),
    }
}

/// A title bar of `height` with its `title`, and the `words` at its right.
pub(super) fn bar(
    (icon, color): (Icon, u32), title: Div, words: Option<AnyElement>, controls: Option<Controls>, text: &CardText, height: Pixels,
) -> Div {
    let zoomed = |length: f32| px(length * text.zoom);
    let kept = controls.as_ref().map_or(px(0.), |controls| controls.kept);
    div()
        .relative()
        .h(height)
        .pl(zoomed(LEFT))
        .pr(zoomed(RIGHT).max(kept + zoomed(INSET)))
        .flex()
        .items_center()
        // Text of every size has the middle of its capitals in the middle of the bar, above its rule.
        .line_height(height - px(1.))
        .pb(px(1.))
        .child(icon.draw(text.title.0 * (14. / 13.), color).mr(zoomed(GAP)))
        .child(title.min_w_0())
        .children(words.map(|words| div().ml_auto().pl(zoomed(GAP)).min_w_0().child(words)))
        .children(controls.map(|controls| {
            controls.element.absolute().top_0().right(zoomed(INSET)).h(height - px(1.)).pl(zoomed(GAP)).bg(rgb(HEADER))
        }))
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

impl Viewer {
    /// The controls of the title bar of `object`: its zoom, Restart, and the cross. A zoom other than
    /// 100% stays without the pointer, and so does the Restart of a terminal with no program, each in
    /// its place.
    pub(super) fn tile_controls(
        &self, object: &BoardObject, terminal: Option<&terminal_view::Card<'_>>, frame: Frame, zoom: f64, cx: &Context<Self>,
    ) -> Option<Controls> {
        let hovered = self.on_title(object, zoom);
        let scale = zoom as f32;
        let ended = terminal.is_some_and(|card| card.reason().is_some());
        let level = self.zoom_control(object, frame, zoom, cx);
        let stays = level.as_ref().map_or(px(0.), |level| level.kept);
        if !hovered && !ended && stays == px(0.) {
            return None;
        }
        let place = || div().size(px(CONTROL * scale)).flex_none();
        let restarts = object.kind == Kind::Terminal && !terminal.is_some_and(|card| card.restarting);
        let kept = if ended || stays > px(0.) {
            stays + px(CONTROL) * if restarts { 2. } else { 1. }
        } else {
            px(0.)
        };
        // Not over the whole of a small tile's title.
        let cross = hovered && frame.w / zoom >= 110.;
        let element = div().flex().items_center()
            .children(level.map(|level| level.element))
            .children(restarts.then(|| {
                if hovered || ended { self.restart(&object.id, scale, cx).into_any_element() } else { place().into_any_element() }
            }))
            .child(if cross { self.cross(&object.id, scale, cx).into_any_element() } else { place().into_any_element() });
        Some(Controls { element, kept: kept * scale })
    }
}
