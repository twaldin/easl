use super::{Action, ChromeTextSize, Frame, Tool, Viewer, app_menu, pixels};
use super::app_menu::Asked;
use super::icons::{self, Icon};
use super::style::{self, control, INSET, floating_bar, icon_button};
use crate::palette::{HAIRLINE, HIGHLIGHT, INK, MUTED, TILE, drawing_color, rgb};
use easl_desktop::{DrawingChange, DrawingColor, DrawingStyle, Fill, Kind};
use gpui::{AnyElement, AvailableSpace, Bounds, Canvas, Context, Div, MouseButton, MouseDownEvent, Pixels, Render, SharedString, Window, canvas, div, point, prelude::*, px, quad, size, transparent_black};

const TOOLS: [(Action, Icon); 7] = [
    (Action::Select, icons::SELECT), (Action::Move, icons::MOVE), (Action::Rectangle, icons::RECTANGLE),
    (Action::Ellipse, icons::ELLIPSE), (Action::Arrow, icons::ARROW), (Action::Text, icons::TEXT),
    (Action::Draw, icons::DRAW),
];
pub(super) const SWATCHES: [(DrawingColor, &str); 7] = [
    (DrawingColor::Default, "Default"), (DrawingColor::Grey, "Grey"), (DrawingColor::Blue, "Blue"),
    (DrawingColor::Green, "Green"), (DrawingColor::Orange, "Orange"), (DrawingColor::Red, "Red"),
    (DrawingColor::Violet, "Violet"),
];
/// A tool's side, and a color's, at 100% chrome text.
const TOOL: f32 = 28.;
const STYLE: f32 = 24.;
const GAP: f32 = 6.;
/// Minimum clear width on either side of the toolbar for pills to sit beside it instead of below it.
pub(super) const CALLOUT_SIDE_MIN: f32 = 192.;
/// Minimum gap between a pill on the toolbar row and the drawing toolbar.
const CALLOUT_TOOLBAR_GAP: f32 = 16.;
/// Around the buttons of a bar: its edge, and the space to them.
const AROUND: f32 = 2. * (1. + INSET);

pub(super) const fn fill_icon(fill: Fill) -> Icon {
    match fill {
        Fill::None => icons::FILL_NONE,
        Fill::Semi => icons::FILL_SEMI,
        Fill::Solid => icons::FILL_SOLID,
    }
}

/// A drawing's color as a dot of `diameter`, ringed while it is the one in use.
pub(super) fn swatch(color: DrawingColor, active: bool, diameter: Pixels) -> Canvas<()> {
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        let center = bounds.center();
        let circle = |radius: Pixels| Bounds::centered_at(center, size(radius * 2., radius * 2.));
        if active {
            let radius = diameter * 0.5;
            window.paint_quad(quad(circle(radius), radius, transparent_black(), px(1.5), rgb(INK), Default::default()));
        }
        let radius = diameter * 0.32;
        let fill = if color == DrawingColor::Default { INK } else { drawing_color(color) };
        window.paint_quad(quad(circle(radius), radius, rgb(fill), px(0.), transparent_black(), Default::default()));
    }).size(diameter)
}

pub(super) struct Tip(pub(super) SharedString, pub(super) Pixels);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        style::bubble(self.0.clone(), self.1)
    }
}

#[derive(Clone, Copy)]
struct Layout {
    /// The bar of the tools, and below it the one of what they draw with.
    bounds: Frame,
    styles: Option<Frame>,
    writable: bool,
}

impl Layout {
    fn new(viewport: Frame, chrome: ChromeTextSize, writable: bool, styled: bool) -> Self {
        let bar = |y: f64, count: usize, side: f32, more: f32| {
            let side = chrome.px(side);
            let w = f64::from(side * count as f32 + px(more + AROUND));
            Frame { x: viewport.x + (viewport.w - w) / 2., y, w, h: f64::from(side + px(AROUND)) }
        };
        let bounds = bar(viewport.y + 12., if writable { TOOLS.len() } else { 1 }, TOOL, 0.);
        let below = bounds.y + bounds.h + f64::from(GAP);
        let styles = (writable && styled).then(|| bar(below, SWATCHES.len() + 1, STYLE, 1. + 2. * INSET));
        Self { bounds, styles, writable }
    }

    fn bottom(self) -> f64 {
        let last = self.styles.unwrap_or(self.bounds);
        last.y + last.h
    }

    fn fits(self, space: Frame) -> bool {
        self.bounds.w.max(self.styles.map_or(0., |styles| styles.w)) <= space.w && self.bottom() + f64::from(GAP) <= space.y + space.h
    }

}

impl Viewer {
    /// The toolbar's layout on the board, ignoring whether a modal dialog temporarily hides it.
    fn board_toolbar_layout_on(&self, scene: Option<&easl_desktop::Scene>, viewport: Frame) -> Option<Layout> {
        if self.hide_board_chrome {
            return None;
        }
        let writable = !self.draining_current_board()
            && matches!(self.availability, super::Availability::Live)
            && scene.or(self.scene.as_ref()).is_some_and(|scene| scene.opening.is_some());
        Some(Layout::new(viewport, self.chrome_text(), writable, writable && self.styles_apply()))
    }

    fn drawing_toolbar_layout(&self, viewport: Frame) -> Option<Layout> {
        // A menu is over the board, not instead of it.
        if self.menu.is_none() && self.dialogs().into_iter().any(|open| open) {
            return None;
        }
        self.board_toolbar_layout_on(None, viewport)
    }

    /// Whether a color or a fill would change something: what is drawn next, or a drawing that is selected.
    fn styles_apply(&self) -> bool {
        matches!(self.tool, Tool::Shape(_) | Tool::Arrow | Tool::Draw)
            || self.scene.as_ref().is_some_and(|scene| {
                scene.objects.iter().any(|object| matches!(object.kind, Kind::Shape | Kind::Arrow) && self.selection.contains(&object.id))
            })
    }

    /// How far down `viewport` the toolbar reaches, also while a dialog hides it.
    #[cfg(test)]
    pub(super) fn toolbar_bottom(&self, viewport: Frame) -> f64 {
        let bar = Layout::new(viewport, self.chrome_text(), true, self.styles_apply());
        if self.hide_board_chrome || self.mod_replaces_tools(viewport) || !bar.fits(viewport) { 0. } else { bar.bottom() - viewport.y }
    }

    /// How far down `viewport` the floating top toolbar and any below-toolbar callout pill row
    /// reach, also while a dialog hides them.
    pub(super) fn top_chrome_bottom(&self, scene: Option<&easl_desktop::Scene>, viewport: Frame) -> f64 {
        let bar = self.board_toolbar_layout_on(scene, viewport)
            .filter(|bar| !self.mod_replaces_tools(viewport) && bar.fits(viewport));
        let mut bottom = bar.map_or(0., |bar| bar.bottom() - viewport.y);
        let has_pills = self.board_tabs.active_attention().iter().any(|item| {
            !self.work.shows(item.id())
                && !(self.hide_board_chrome
                    && matches!(item.reason, super::attention::Reason::Marked | super::attention::Reason::Done))
        });
        if has_pills && !self.hide_board_chrome {
            let chrome = self.chrome_text();
            let height = f64::from(chrome.px(26.));
            let toolbar_margin = 12_f64.max(f64::from(chrome.px(CALLOUT_TOOLBAR_GAP))).ceil();
            let least = f64::from(chrome.px(CALLOUT_SIDE_MIN));
            let (y, _) = beside_toolbar_layout(viewport, bar, 12., toolbar_margin, height, least);
            bottom = bottom.max(y + height - viewport.y);
        }
        bottom
    }

    /// How far down `viewport` the toolbar and any active styles bar reach.
    pub(super) fn toolbar_with_styles_bottom(&self, viewport: Frame) -> f64 {
        self.toolbar_for_callouts(viewport).map_or(0., |bar| bar.bottom() - viewport.y)
    }

    fn toolbar_for_callouts(&self, viewport: Frame) -> Option<Layout> {
        self.drawing_toolbar_layout(viewport).filter(|bar| bar.fits(viewport) && !self.mod_replaces_tools(viewport))
    }

    /// Where an opt-in top Prompt fits beneath the drawing and away-notice controls.
    pub(super) fn top_prompt(&self, scene: Option<&easl_desktop::Scene>, viewport: Frame) -> Option<f64> {
        if super::settings::get().prompt_appearance.edge != super::settings::PromptEdge::Top {
            return None;
        }
        let chrome = self.chrome_text();
        let bar = self.board_toolbar_layout_on(scene, viewport).filter(|bar| bar.fits(viewport));
        let top = top_prompt_row(viewport, bar, f64::from(chrome.px(26.)));
        let mod_row = self.mod_prompt_height(viewport).map_or(0., f64::from);
        let room = viewport.y + viewport.h - top - self.tile_bar_height(scene, false) - mod_row;
        (room >= f64::from(chrome.px(180.))).then_some(top)
    }

    /// What is free in the row of the toolbar, `margin` from the sides of `viewport` and clear of the toolbar, in
    /// stretches of `least` at least, and where in it something `height` high goes. Where there is none, below the toolbar.
    pub(super) fn beside_toolbar(&self, viewport: Frame, margin: f64, height: f64, least: f64) -> (f64, Vec<[f64; 2]>) {
        let chrome = self.chrome_text();
        let bar = self.toolbar_for_callouts(viewport);
        let toolbar_margin = margin.max(f64::from(chrome.px(CALLOUT_TOOLBAR_GAP))).ceil();
        beside_toolbar_layout(viewport, bar, margin, toolbar_margin, height, least)
    }

    pub(super) fn view_below_toolbar(&self, viewport: Frame, shown: Frame) -> Option<Frame> {
        let toolbar = self.drawing_toolbar_layout(viewport).filter(|bar| bar.fits(viewport))?.bounds;
        if self.mod_replaces_tools(viewport) || !toolbar.intersects(shown) {
            return None;
        }
        let top = toolbar.y + toolbar.h;
        Some(Frame { y: top, h: (viewport.y + viewport.h - top).max(0.), ..viewport })
    }

    pub(super) fn drawing_overlay(&self, viewport: Frame, cx: &Context<Self>) -> Option<Canvas<[Option<AnyElement>; 3]>> {
        let empty = self.scene.as_ref()?.objects.is_empty();
        let chrome = self.chrome_text();
        let layout = self.drawing_toolbar_layout(viewport).filter(|bar| bar.fits(viewport));
        if layout.is_none() && !empty {
            return None;
        }
        let viewer = cx.entity().downgrade();
        let starts = empty.then(|| {
            let actions: &[_] = if self.writable_scene().is_some() {
                &[Action::NewTerminal, Action::NewNote, Action::OpenFileAsCode]
            } else {
                &[]
            };
            self.starts("Board is empty", actions, viewport.w, chrome, cx)
        });
        let toolbar = layout.map(|layout| (self.tools(layout.writable, chrome, cx), layout.styles.map(|_| self.styles(chrome, cx))));
        Some(canvas(move |_, window, cx| {
            // The Prompt measures itself in prepaint, before this sibling.
            let ([top, bottom], replaced) = viewer.upgrade().map_or(([0.; 2], false), |viewer| {
                let viewer = viewer.read(cx);
                (viewer.composer_insets(None, viewport), viewer.mod_replaces_tools(viewport))
            });
            let room = Frame { h: (viewport.h - bottom).max(0.), ..viewport };
            let space = Frame { y: viewport.y + top, h: (room.h - top).max(0.), ..room };
            let shown = layout.filter(|bar| !replaced && bar.fits(room));
            let (tools, styles) = toolbar.zip(shown).map_or((None, None), |((tools, styles), layout)| {
                let mut place = |bar: Div, bounds: Frame| {
                    let mut bar = bar.into_any_element();
                    bar.prepaint_as_root(point(pixels(bounds.x), pixels(bounds.y)), size(
                        AvailableSpace::Definite(pixels(bounds.w)), AvailableSpace::Definite(pixels(bounds.h)),
                    ), window, cx);
                    bar
                };
                (Some(place(tools, layout.bounds)), styles.zip(layout.styles).map(|(styles, bounds)| place(styles, bounds)))
            });
            let notice = starts.and_then(|starts| {
                let mut notice = starts.into_any_element();
                let measured = notice.layout_as_root(size(AvailableSpace::MaxContent, AvailableSpace::MaxContent), window, cx);
                let [w, h] = [measured.width, measured.height].map(f64::from);
                let top = (space.y + (space.h - h) / 2.).max(shown.map_or(space.y, |bar| bar.bottom() + f64::from(GAP)));
                if top + h > space.y + space.h || w > space.w {
                    return None;
                }
                notice.prepaint_at(point(pixels((space.x + (space.w - w) / 2.).round()), pixels(top.round())), window, cx);
                Some(notice)
            });
            [notice, tools, styles]
        }, |_, elements, window, cx| {
            for mut element in elements.into_iter().flatten() {
                element.paint(window, cx);
            }
        }).absolute().inset_0())
    }
}

fn top_prompt_row(viewport: Frame, bar: Option<Layout>, pill_height: f64) -> f64 {
    bar.map_or(viewport.y + 12., |bar| (bar.bottom() + f64::from(GAP)).ceil()) + pill_height
}

fn beside_toolbar_layout(
    viewport: Frame, bar: Option<Layout>, margin: f64, toolbar_margin: f64, height: f64, least: f64,
) -> (f64, Vec<[f64; 2]>) {
    let ends = [(viewport.x + margin).ceil(), (viewport.x + viewport.w - margin).floor()];
    let full = if ends[1] > ends[0] { vec![ends] } else { Vec::new() };
    let Some(bar) = bar else {
        return ((viewport.y + margin).ceil(), full);
    };
    let bounds = bar.bounds;
    let free: Vec<_> = [
        [ends[0], (bounds.x - toolbar_margin).floor()],
        [(bounds.x + bounds.w + toolbar_margin).ceil(), ends[1]],
    ]
        .into_iter()
        .filter(|[from, to]| to - from >= least)
        .collect();
    if free.is_empty() {
        ((bar.bottom() + f64::from(GAP)).ceil(), full)
    } else {
        ((bounds.y + (bounds.h - height) / 2.).round(), free)
    }
}

/// A bar of buttons that takes every press on it.
fn bar() -> Div {
    floating_bar(div()).size_full().flex().items_center().p(px(INSET))
        .block_mouse_except_scroll()
        .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_: &MouseDownEvent, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Middle, |_: &MouseDownEvent, _, cx| cx.stop_propagation())
}

impl Viewer {
    /// What there is to do where there is nothing yet.
    pub(super) fn starts(&self, title: &'static str, actions: &[Action], room: f64, chrome: ChromeTextSize, cx: &Context<Self>) -> Div {
        let width = chrome.px(254.).min(pixels(room - 24.));
        style::sheet(div()).w(width).bg(rgb(TILE)).flex().flex_col().p(px(style::ROOM)).text_size(chrome.px(13.)).line_height(chrome.px(20.)).text_color(rgb(INK))
            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, _, cx| cx.stop_propagation())
            .child(div().px(px(8.)).py(px(4.)).text_size(chrome.px(12.)).text_color(rgb(MUTED)).child(title))
            .children(actions.iter().enumerate().map(|(i, &action)| {
                div().id(("start", i)).h(chrome.px(28.)).flex().items_center().gap_2().px(px(8.)).rounded(control()).cursor_pointer()
                    .hover(|row| row.bg(rgb(HIGHLIGHT))).active(|row| row.opacity(0.7))
                    .children(app_menu::icon(action).map(|icon| icon.draw(chrome.px(16.), MUTED)))
                    .child(div().flex_1().child(action.label()))
                    .children(self.shortcuts.display(action).map(|key| div().text_size(chrome.px(12.)).text_color(rgb(MUTED)).child(key)))
                    .on_click(cx.listener(move |viewer, _, window, cx| viewer.dispatch_action(action, Asked::Menu, window, cx)))
            }))
    }

    fn tools(&self, writable: bool, chrome: ChromeTextSize, cx: &Context<Self>) -> Div {
        let count = if writable { TOOLS.len() } else { 1 };
        bar().children(TOOLS.into_iter().take(count).enumerate().map(|(i, (action, icon))| {
            let tool = app_menu::tool(action, writable).unwrap();
            let viewer = cx.entity().downgrade();
            icon_button(("drawing-tool", i), icon, self.tool == tool, TOOL, chrome)
                .tooltip(move |_, cx| {
                    let key = viewer.upgrade().and_then(|viewer| viewer.read(cx).shortcuts.display(action));
                    cx.new(|_| style::Tip { does: action.label().into(), key: key.map(Into::into), chrome }).into()
                })
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    viewer.leave_tile(window, cx);
                    viewer.set_tool(tool);
                    cx.notify();
                }))
        }))
    }

    /// The style of the first drawing that is selected, or else that of the next one.
    fn shown_style(&self) -> DrawingStyle {
        let selected = self.scene.as_ref().filter(|_| self.tool == Tool::Select).and_then(|scene| {
            self.selection.objects(scene).find_map(|object| match (object.shape(), object.arrow()) {
                (Some(shape), _) => Some(DrawingStyle { color: shape.color, fill: shape.fill }),
                (_, Some(arrow)) => Some(DrawingStyle { color: arrow.color, ..self.drawing_style }),
                _ => None,
            })
        });
        selected.unwrap_or(self.drawing_style)
    }

    fn styles(&self, chrome: ChromeTextSize, cx: &Context<Self>) -> Div {
        let button = |id: usize, label: &'static str, change: fn(&Self, usize) -> DrawingChange| {
            div().id(("drawing-style", id)).size(chrome.px(STYLE)).flex_none().flex().items_center().justify_center()
                .rounded(control()).cursor_pointer().hover(|button| button.bg(rgb(HIGHLIGHT)))
                .tooltip(style::tip(label, None, chrome))
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let change = change(viewer, id);
                    viewer.choose_drawing_style(change, window, cx);
                }))
        };
        let DrawingStyle { color: shown, fill } = self.shown_style();
        let fill_label = match fill { Fill::None => "Fill: None", Fill::Semi => "Fill: Tint", Fill::Solid => "Fill: Solid" };
        bar()
            .children(SWATCHES.into_iter().enumerate().map(|(i, (color, label))| {
                button(i, label, |_, i| DrawingChange::Color(SWATCHES[i].0))
                    .child(swatch(color, shown == color, chrome.px(16.)))
            }))
            .child(div().w(px(1.)).h(chrome.px(14.)).mx(px(INSET)).bg(rgb(HAIRLINE)))
            .child(button(SWATCHES.len(), fill_label, |viewer, _| DrawingChange::Fill(viewer.shown_style().fill.next()))
                .child(fill_icon(fill).draw(chrome.px(16.), MUTED)))
    }

    pub(super) fn choose_drawing_style(&mut self, change: DrawingChange, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_scene().is_none() {
            return;
        }
        self.leave_tile(window, cx);
        match change {
            DrawingChange::Color(color) => self.drawing_style.color = color,
            DrawingChange::Fill(fill) => self.drawing_style.fill = fill,
            DrawingChange::Zoom(_) | DrawingChange::TextSize(..) => {}
        }
        self.edits.queue_style(&self.selection, change);
        self.drain_edits();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_toolbar_clears_the_dock() {
        for scale in [100, 115, 130, 150] {
            let chrome = ChromeTextSize::from_percent(scale).unwrap();
            for (w, styled) in [360., 480., 660., 960.].into_iter().flat_map(|w| [(w, false), (w, true)]) {
                let viewport = Frame { x: 0., y: 0., w, h: 600. };
                let toolbar = Layout::new(viewport, chrome, true, styled);
                assert!(toolbar.fits(viewport));
                let bottom = toolbar.bottom();
                assert!(bottom > toolbar.bounds.y + toolbar.bounds.h || !styled);
                assert!(!toolbar.fits(Frame { h: bottom + 5., ..viewport }));
                assert!(toolbar.fits(Frame { h: bottom + 7., ..viewport }));
            }
        }
    }

    #[test]
    fn beside_toolbar_drops_below_when_narrow_and_clears_styles_bar() {
        for scale in [100, 115, 130, 150] {
            let chrome = ChromeTextSize::from_percent(scale).unwrap();
            let height = f64::from(chrome.px(26.));
            let least = f64::from(chrome.px(CALLOUT_SIDE_MIN));
            let toolbar_margin = 12_f64.max(f64::from(chrome.px(CALLOUT_TOOLBAR_GAP))).ceil();
            for styled in [false, true] {
                // Default macOS 960x552 with 440px Work panel (520px canvas) drops cleanly below the toolbar.
                let narrow = Frame { x: 0., y: 0., w: 520., h: 520. };
                let bar = Layout::new(narrow, chrome, true, styled);
                let (y, free) = beside_toolbar_layout(narrow, Some(bar), 12., toolbar_margin, height, least);
                assert!(y >= bar.bottom() + f64::from(GAP), "scale={scale} styled={styled}: y={y} bottom={}", bar.bottom());
                assert_eq!(free, vec![[12., 508.]]);
            }
            // Default 960px width with Work closed stays beside the toolbar at 100% with clear separation.
            if scale == 100 {
                let wide = Frame { x: 0., y: 0., w: 960., h: 656. };
                let bar = Layout::new(wide, chrome, true, false);
                let (y, free) = beside_toolbar_layout(wide, Some(bar), 12., toolbar_margin, height, least);
                assert!(y < bar.bottom());
                assert_eq!(free.len(), 2);
                assert!(bar.bounds.x - free[0][1] >= toolbar_margin);
                assert!(free[1][0] - (bar.bounds.x + bar.bounds.w) >= toolbar_margin);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn every_button_press_in_a_click_sequence_advances_fill() {
        use gpui::{AnyWindowHandle, Modifiers, MouseUpEvent, PlatformInput};

        super::super::tests::with_keyboard_board(serde_json::json!([]), |cx, handle| {
            handle.update(cx, |viewer, _, _| viewer.tool = Tool::Shape(super::super::ShapeTool::Rect)).unwrap();
            let handle: AnyWindowHandle = handle.into();
            for (click_count, expected) in [(1, Fill::Semi), (2, Fill::Solid), (3, Fill::None)] {
                handle.update(cx, |view, window, cx| {
                    window.draw(cx).clear(cx);
                    let viewer = view.clone().downcast::<Viewer>().unwrap();
                    let viewport = viewer.read(cx).viewport(window);
                    let styles = Layout::new(viewport, ChromeTextSize::default(), true, true).styles.unwrap();
                    let position = point(pixels(styles.x + styles.w - 17.), pixels(styles.y + 17.));
                    let modifiers = Modifiers::default();
                    window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left, position, click_count, modifiers, first_mouse: false,
                    }), cx);
                    window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left, position, click_count, modifiers,
                    }), cx);
                    assert_eq!(viewer.read(cx).drawing_style.fill, expected);
                }).unwrap();
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pills_on_a_narrow_read_only_board_stay_below_its_one_visible_tool() {
        super::super::tests::with_keyboard_board(serde_json::json!([]), |cx, handle| {
            handle.update(cx, |viewer, _, _| {
                let viewport = Frame { x: 0., y: 0., w: 200., h: 552. };
                viewer.scene.as_mut().unwrap().opening = None;
                viewer.set_chrome_text(ChromeTextSize::from_percent(150).unwrap());
                let chrome = viewer.chrome_text();
                let actual = viewer.drawing_toolbar_layout(viewport).unwrap();
                assert!(actual.fits(viewport) && !actual.writable);
                let height = f64::from(chrome.px(26.));
                let (y, free) = viewer.beside_toolbar(viewport, 12., height, f64::from(chrome.px(CALLOUT_SIDE_MIN)));
                assert_eq!(free, [[12., 188.]]);
                assert!(y > actual.bottom());
                assert_eq!(viewer.toolbar_with_styles_bottom(viewport), actual.bottom());
                assert!(top_prompt_row(viewport, Some(actual), height) >= y + height);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn toolbar_with_styles_bottom_clears_styles_when_drawing_tool_active() {
        super::super::tests::with_keyboard_board(serde_json::json!([]), |cx, handle| {
            handle.update(cx, |viewer, window, _| {
                let viewport = viewer.viewport(window);
                let plain = viewer.toolbar_bottom(viewport);
                assert_eq!(viewer.toolbar_with_styles_bottom(viewport), plain);
                viewer.tool = Tool::Shape(super::super::ShapeTool::Rect);
                let with_styles = viewer.toolbar_with_styles_bottom(viewport);
                let styles = Layout::new(viewport, viewer.chrome_text(), true, true).styles.unwrap();
                assert_eq!(viewer.toolbar_bottom(viewport), with_styles);
                assert!(with_styles >= styles.y + styles.h - viewport.y);
                assert!(with_styles > plain);
            }).unwrap();
        });
    }
}
