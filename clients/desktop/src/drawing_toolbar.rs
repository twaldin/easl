use super::{Action, ChromeTextSize, Frame, Tool, Viewer, app_menu, ellipse, message, paint, pixels, point_in, polyline, stroke};
use crate::palette::{HAIRLINE, HIGHLIGHT, INK, MUTED, PANEL, drawing_color};
use easl_desktop::{DrawingChange, DrawingColor, DrawingStyle, Fill};
use gpui::{AnyElement, AvailableSpace, Canvas, Context, MouseButton, MouseDownEvent, PathBuilder, Render, SharedString, StyleRefinement, WeakEntity, Window, canvas, div, point, prelude::*, px, rgb, size};

const TOOLS: [(Action, Icon); 7] = [
    (Action::Select, Icon::Select), (Action::Move, Icon::Move), (Action::Rectangle, Icon::Rect),
    (Action::Ellipse, Icon::Ellipse), (Action::Arrow, Icon::Arrow), (Action::Text, Icon::Text),
    (Action::Draw, Icon::Draw),
];
const SWATCHES: [(DrawingColor, &str); 7] = [
    (DrawingColor::Default, "Default"), (DrawingColor::Grey, "Grey"), (DrawingColor::Blue, "Blue"),
    (DrawingColor::Green, "Green"), (DrawingColor::Orange, "Orange"), (DrawingColor::Red, "Red"),
    (DrawingColor::Violet, "Violet"),
];
const GAP: f32 = 6.;
pub(super) const NOTICE_TOP: f64 = 24.;

#[derive(Clone, Copy)]
enum Icon {
    Select, Move, Rect, Ellipse, Arrow, Text, Draw, Color(DrawingColor, bool), Fill(Fill),
}

fn glyph(icon: Icon, color: u32, size: f32) -> Canvas<()> {
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        let origin = bounds.center() - gpui::point(px(size), px(size));
        let point = |x, y| point_in(origin, [x * size, y * size]);
        let line = |window: &mut Window, points: &[[f32; 2]]| {
            paint(window, polyline(origin, points.iter().map(|[x, y]| [x * size, y * size]), 1.35).build(), color);
        };
        let filled = |window: &mut Window, points: &[[f32; 2]]| {
            let mut path = PathBuilder::fill();
            path.add_polygon(&points.iter().map(|&[x, y]| point(x, y)).collect::<Vec<_>>(), true);
            paint(window, path.build(), color);
        };
        let circle = |window: &mut Window, builder, radius: f32, color| {
            paint(window, ellipse(builder, point(1. - radius, 1. - radius), [2. * radius * size; 2], 0.).build(), color);
        };
        match icon {
            Icon::Select => filled(window, &[[0.4, 0.13], [1.64, 1.08], [1.02, 1.14], [0.86, 1.8], [0.4, 1.38]]),
            Icon::Move => {
                line(window, &[[0.18, 1.], [1.82, 1.]]);
                line(window, &[[1., 0.18], [1., 1.82]]);
                for points in [
                    [[0.52, 0.68], [0.18, 1.], [0.52, 1.32]], [[1.48, 0.68], [1.82, 1.], [1.48, 1.32]],
                    [[0.68, 0.52], [1., 0.18], [1.32, 0.52]], [[0.68, 1.48], [1., 1.82], [1.32, 1.48]],
                ] { line(window, &points); }
            }
            Icon::Rect | Icon::Fill(_) => {
                let right = [1.68, 1.68];
                line(window, &[[0.32, 0.32], [1.68, 0.32], right, [0.32, 1.68], [0.32, 0.32]]);
                let edge = match icon {
                    Icon::Fill(Fill::Semi) => 1.,
                    Icon::Fill(Fill::Solid) => 1.68,
                    _ => return,
                };
                filled(window, &[[0.32, 0.32], [edge, 0.32], [edge, 1.68], [0.32, 1.68]]);
            }
            Icon::Ellipse => circle(window, stroke(1.35), 0.74, color),
            Icon::Arrow => {
                line(window, &[[0.29, 1.7], [1.7, 0.29]]);
                line(window, &[[0.91, 0.29], [1.7, 0.29], [1.7, 1.08]]);
            }
            Icon::Text => {
                line(window, &[[0.27, 0.34], [1.73, 0.34]]);
                line(window, &[[1., 0.34], [1., 1.72]]);
            }
            Icon::Draw => {
                line(window, &[[0.37, 1.63], [0.55, 0.99], [1.44, 0.12], [1.88, 0.56], [1., 1.45], [0.37, 1.63]]);
                line(window, &[[1.21, 0.35], [1.65, 0.79]]);
            }
            Icon::Color(swatch, active) => {
                if active { circle(window, stroke(1.), 0.96, INK); }
                circle(window, PathBuilder::fill(), 0.68, if swatch == DrawingColor::Default { INK } else { drawing_color(swatch) });
            }
        }
    }).size_full()
}

struct Tip(SharedString, ChromeTextSize);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().px_2().py_1().rounded(px(5.)).border_1().border_color(rgb(HAIRLINE))
            .bg(rgb(PANEL)).text_color(rgb(INK)).text_size(self.1.px(11.)).child(self.0.clone())
    }
}

#[derive(Clone, Copy)]
struct Layout {
    bounds: Frame,
    writable: bool,
    wrap: bool,
}

impl Layout {
    fn new(viewport: Frame, chrome: ChromeTextSize, writable: bool) -> Self {
        let unit = f64::from(chrome.px(24.));
        let style_count = (SWATCHES.len() + 1) as f64;
        let wide = unit * (TOOLS.len() as f64 + style_count) + f64::from(2. * GAP + 10.);
        let wrap = writable && wide + 24. > viewport.w;
        let (w, h) = if !writable {
            (unit + 10., unit + 10.)
        } else if wrap {
            (unit * style_count + f64::from(GAP + 10.), 2. * unit + 12.)
        } else {
            (wide, unit + 10.)
        };
        let bounds = Frame { x: viewport.x + (viewport.w - w) / 2., y: 12., w, h };
        Self { bounds, writable, wrap }
    }

    fn bottom(self) -> f64 {
        self.bounds.y + self.bounds.h
    }

    fn fits(self, space: Frame) -> bool {
        self.bounds.w <= space.w && self.bottom() + f64::from(GAP) <= space.h
    }

    fn notice_top(shown: Option<Self>) -> f64 {
        shown.map_or(NOTICE_TOP, |bar| bar.bottom() + f64::from(GAP))
    }
}

impl Viewer {
    fn drawing_toolbar_layout(&self, viewport: Frame) -> Option<Layout> {
        if self.hide_board_chrome || self.drawer || self.dialogs().into_iter().any(|open| open) {
            return None;
        }
        Some(Layout::new(viewport, self.chrome_text(), self.edit_scene().is_some()))
    }

    pub(super) fn view_below_toolbar(&self, viewport: Frame, shown: Frame) -> Option<Frame> {
        let toolbar = self.drawing_toolbar_layout(viewport).filter(|bar| bar.fits(viewport))?.bounds;
        if !toolbar.intersects(shown) {
            return None;
        }
        let top = toolbar.y + toolbar.h;
        Some(Frame { y: top, h: viewport.h - top, ..viewport })
    }

    pub(super) fn drawing_overlay(&mut self, viewport: Frame, cx: &mut Context<Self>) -> Option<Canvas<[Option<AnyElement>; 2]>> {
        let empty = self.scene.as_ref()?.objects.is_empty();
        let chrome = self.chrome_text();
        let layout = self.drawing_toolbar_layout(viewport).filter(|bar| bar.fits(viewport));
        if layout.is_none() && !empty {
            return None;
        }
        let viewer = cx.entity().downgrade();
        let toolbar = layout.map(|layout| {
            let state = State { writable: layout.writable, wrap: layout.wrap, chrome, tool: self.tool, style: self.drawing_style };
            if self.drawing_toolbar.as_ref().is_none_or(|bar| bar.read(cx).state != state) {
                let viewer = viewer.clone();
                self.drawing_toolbar = Some(cx.new(|_| Toolbar { viewer, state }));
            }
            let bounds = layout.bounds;
            let mut style = StyleRefinement::default();
            style.size.width = Some(pixels(bounds.w).into());
            style.size.height = Some(pixels(bounds.h).into());
            self.drawing_toolbar.as_ref().unwrap().clone().cached(style).into_any_element()
        });
        Some(canvas(move |_, window, cx| {
            // The Prompt measures itself in prepaint, before this sibling.
            let dock = viewer.upgrade().map_or(0., |viewer| viewer.read(cx).composer_dock_height());
            let space = Frame { h: (viewport.h - dock).max(0.), ..viewport };
            let shown = layout.filter(|bar| bar.fits(space));
            let toolbar = toolbar.zip(shown).map(|(mut bar, layout)| {
                let bounds = layout.bounds;
                bar.prepaint_as_root(point(pixels(bounds.x), pixels(bounds.y)), size(
                    AvailableSpace::Definite(pixels(bounds.w)), AvailableSpace::Definite(pixels(bounds.h)),
                ), window, cx);
                bar
            });
            let notice = empty.then(|| {
                let width = chrome.px(560.).min((window.viewport_size().width - px(48.)).max(px(0.)));
                let mut notice = div().size_full().overflow_hidden().child(message(
                    "Board is empty", "No objects to preview", false, width, chrome, Layout::notice_top(shown),
                )).into_any_element();
                notice.prepaint_as_root(point(px(0.), px(0.)), size(
                    AvailableSpace::Definite(pixels(space.w)), AvailableSpace::Definite(pixels(space.h)),
                ), window, cx);
                notice
            });
            [notice, toolbar]
        }, |_, elements, window, cx| {
            for mut element in elements.into_iter().flatten() {
                element.paint(window, cx);
            }
        }).absolute().inset_0())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct State {
    writable: bool,
    wrap: bool,
    chrome: ChromeTextSize,
    tool: Tool,
    style: DrawingStyle,
}

pub(super) struct Toolbar {
    viewer: WeakEntity<Viewer>,
    state: State,
}

impl Render for Toolbar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.upgrade() else { return div() };
        let State { writable, wrap, chrome, tool: active_tool, style } = self.state;
        let unit = chrome.px(24.);
        let count = if writable { TOOLS.len() } else { 1 };
        let button = |id: usize, label: &'static str, action: Option<Action>, icon, active| {
            let viewer = self.viewer.clone();
            div().id(("drawing-tool", id)).size(unit).flex_none().rounded(px(5.))
                .cursor_pointer().when(active, |button| button.bg(rgb(HIGHLIGHT)))
                .hover(|button| button.bg(rgb(HIGHLIGHT)))
                .on_hover(cx.listener(|_, _, _, cx| cx.notify()))
                .tooltip(move |_, cx| {
                    let key = action.and_then(|action| viewer.upgrade()?.read(cx).shortcuts.display(action));
                    let label = key.map_or_else(|| label.into(), |key| format!("{label} ({key})").into());
                    cx.new(|_| Tip(label, chrome)).into()
                })
                .child(glyph(icon, if active { INK } else { MUTED }, f32::from(chrome.px(7.))))
        };
        let row = div().flex().children(TOOLS.into_iter().take(count).enumerate().map(|(i, (action, icon))| {
            let tool = app_menu::tool(action, writable).unwrap();
            button(i, action.label(), Some(action), icon, active_tool == tool)
                .on_mouse_down(MouseButton::Left, window.listener_for(&viewer, move |viewer, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    viewer.leave_tile(window, cx);
                    viewer.set_tool(tool);
                    cx.notify();
                }))
        }));
        let mut bar = div().size_full().flex().items_center()
            .p_1().rounded(px(8.)).border_1().border_color(rgb(HAIRLINE)).bg(rgb(PANEL))
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_: &gpui::MouseDownEvent, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_: &gpui::MouseDownEvent, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_: &gpui::MouseDownEvent, _, cx| cx.stop_propagation());
        if !writable {
            return bar.child(row);
        }
        let divider = || div().w(px(GAP)).h(chrome.px(13.)).flex().justify_center()
            .child(div().w(px(1.)).h_full().bg(rgb(HAIRLINE)));
        let fill = style.fill;
        let fill_label = match fill { Fill::None => "Fill: None", Fill::Semi => "Fill: Tint", Fill::Solid => "Fill: Solid" };
        let styles = div().flex().items_center().children(SWATCHES.into_iter().enumerate().map(|(i, (color, label))| {
            button(TOOLS.len() + i, label, None, Icon::Color(color, style.color == color), false)
                .on_mouse_down(MouseButton::Left, window.listener_for(&viewer, move |viewer, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    viewer.choose_drawing_style(DrawingChange::Color(color), window, cx);
                }))
        })).child(divider()).child(button(TOOLS.len() + SWATCHES.len(), fill_label, None, Icon::Fill(fill), false)
            .on_mouse_down(MouseButton::Left, window.listener_for(&viewer, |viewer, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                viewer.choose_drawing_style(DrawingChange::Fill(viewer.drawing_style.fill.next()), window, cx);
            })));
        if wrap {
            bar = bar.flex_col().gap(px(2.));
        }
        bar.child(row).when(!wrap, |bar| bar.child(divider())).child(styles)
    }
}

impl Viewer {
    fn choose_drawing_style(&mut self, change: DrawingChange, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_scene().is_none() {
            return;
        }
        self.leave_tile(window, cx);
        match change {
            DrawingChange::Color(color) => self.drawing_style.color = color,
            DrawingChange::Fill(fill) => self.drawing_style.fill = fill,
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
    fn notices_clear_each_toolbar_row_and_the_toolbar_clears_the_dock() {
        for (scale, heights) in [
            (100, [60., 34., 34., 34.]),
            (115, [67.2, 37.6, 37.6, 37.6]),
            (130, [74.4, 74.4, 41.2, 41.2]),
            (150, [84., 84., 46., 46.]),
        ] {
            let chrome = ChromeTextSize::from_percent(scale).unwrap();
            for (w, height) in [360., 480., 660., 960.].into_iter().zip(heights) {
                let viewport = Frame { x: 0., y: 0., w, h: 600. };
                let toolbar = Layout::new(viewport, chrome, true);
                assert!(toolbar.fits(viewport));
                let bottom = 12. + height;
                assert!((toolbar.bottom() - bottom).abs() < 0.1);
                assert!(Layout::notice_top(Some(toolbar)) >= bottom + 5.9);
                assert!(!toolbar.fits(Frame { h: bottom + 5., ..viewport }));
                assert!(toolbar.fits(Frame { h: bottom + 7., ..viewport }));
            }
        }
        assert_eq!(Layout::notice_top(None), 24.);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn every_button_press_in_a_click_sequence_advances_fill() {
        use gpui::{AnyWindowHandle, Modifiers, MouseUpEvent, PlatformInput};

        super::super::tests::with_keyboard_board(serde_json::json!([]), |cx, handle| {
            let handle: AnyWindowHandle = handle.into();
            for (click_count, expected) in [(1, Fill::Semi), (2, Fill::Solid), (3, Fill::None)] {
                handle.update(cx, |view, window, cx| {
                    window.draw(cx).clear(cx);
                    let viewer = view.clone().downcast::<Viewer>().unwrap();
                    let viewport = viewer.read(cx).viewport(window);
                    let layout = Layout::new(viewport, ChromeTextSize::default(), true);
                    let position = point(pixels(layout.bounds.x + layout.bounds.w - 17.), px(29.));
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
}
