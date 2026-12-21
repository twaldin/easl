use super::{Action, ChromeTextSize, Frame, Viewer, app_menu, message, pixels};
use crate::palette::{HAIRLINE, HIGHLIGHT, INK, MUTED, PANEL, drawing_color};
use easl_desktop::{DrawingChange, DrawingColor, Fill};
use gpui::{AnyElement, AvailableSpace, Bounds, Canvas, Context, Div, MouseButton, MouseDownEvent, Pixels, Render, SharedString, TransformationMatrix, Window, canvas, div, point, prelude::*, px, quad, rgb, size, transparent_black};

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

macro_rules! mask {
    ($shape:literal) => {
        concat!(
            "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 20 20' fill='none' ",
            "stroke='black' stroke-width='1.93' stroke-linecap='round' stroke-linejoin='round'>",
            $shape, "</svg>"
        ).as_bytes()
    };
}

fn glyph(icon: Icon, color: u32, diameter: Pixels) -> Canvas<()> {
    canvas(|_, _, _| {}, move |bounds, (), window, cx| {
        let center = bounds.center();
        if let Icon::Color(swatch, active) = icon {
            let circle = |radius: Pixels| Bounds::centered_at(center, size(radius * 2., radius * 2.));
            if active {
                let radius = diameter * 0.48 + px(0.5);
                window.paint_quad(quad(circle(radius), radius, transparent_black(), px(1.), rgb(INK), Default::default()));
            }
            let radius = diameter * 0.34;
            let fill = if swatch == DrawingColor::Default { INK } else { drawing_color(swatch) };
            window.paint_quad(quad(circle(radius), radius, rgb(fill), px(0.), transparent_black(), Default::default()));
            return;
        }
        let (name, data) = match icon {
            Icon::Select => ("easl-draw-select", mask!("<path d='M4 1.3 16.4 10.8 10.2 11.4 8.6 18 4 13.8Z' fill='black' stroke='none'/>")),
            Icon::Move => ("easl-draw-move", mask!("<path d='M1.8 10H18.2 M10 1.8V18.2 M5.2 6.8 1.8 10 5.2 13.2 M14.8 6.8 18.2 10 14.8 13.2 M6.8 5.2 10 1.8 13.2 5.2 M6.8 14.8 10 18.2 13.2 14.8'/>")),
            Icon::Rect | Icon::Fill(Fill::None) => ("easl-draw-rect", mask!("<rect x='3.2' y='3.2' width='13.6' height='13.6'/>")),
            Icon::Fill(Fill::Semi) => ("easl-draw-tint", mask!("<rect x='3.2' y='3.2' width='13.6' height='13.6'/><path d='M3.2 3.2H10V16.8H3.2Z' fill='black' stroke='none'/>")),
            Icon::Fill(Fill::Solid) => ("easl-draw-solid", mask!("<rect x='3.2' y='3.2' width='13.6' height='13.6' fill='black'/>")),
            Icon::Ellipse => ("easl-draw-ellipse", mask!("<circle cx='10' cy='10' r='7.4'/>")),
            Icon::Arrow => ("easl-draw-arrow", mask!("<path d='M2.9 17 17 2.9 M9.1 2.9H17V10.8'/>")),
            Icon::Text => ("easl-draw-text", mask!("<path d='M2.7 3.4H17.3 M10 3.4V17.2'/>")),
            Icon::Draw => ("easl-draw-pen", mask!("<path d='M3.7 16.3 5.5 9.9 14.4 1.2 18.8 5.6 10 14.5Z M12.1 3.5 16.5 7.9'/>")),
            Icon::Color(..) => unreachable!(),
        };
        let bounds = Bounds::centered_at(center, size(diameter, diameter));
        // GPUI rasterizes a mask only on an atlas miss, not on every camera frame.
        if let Err(error) = window.paint_svg(bounds, name.into(), Some(data), TransformationMatrix::unit(), rgb(color).into(), cx) {
            eprintln!("drawing toolbar icon {name}: {error}");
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

    pub(super) fn drawing_overlay(&self, viewport: Frame, cx: &Context<Self>) -> Option<Canvas<[Option<AnyElement>; 2]>> {
        let empty = self.scene.as_ref()?.objects.is_empty();
        let chrome = self.chrome_text();
        let layout = self.drawing_toolbar_layout(viewport).filter(|bar| bar.fits(viewport));
        if layout.is_none() && !empty {
            return None;
        }
        let viewer = cx.entity().downgrade();
        let toolbar = layout.map(|layout| self.toolbar(layout, chrome, cx).into_any_element());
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

impl Viewer {
    fn toolbar(&self, layout: Layout, chrome: ChromeTextSize, cx: &Context<Self>) -> Div {
        let Layout { writable, wrap, .. } = layout;
        let viewer = cx.entity().downgrade();
        let unit = chrome.px(24.);
        let count = if writable { TOOLS.len() } else { 1 };
        let button = |id: usize, label: &'static str, action: Option<Action>, icon, active| {
            let viewer = viewer.clone();
            div().id(("drawing-tool", id)).size(unit).flex_none().rounded(px(5.))
                .cursor_pointer().when(active, |button| button.bg(rgb(HIGHLIGHT)))
                .hover(|button| button.bg(rgb(HIGHLIGHT)))
                .tooltip(move |_, cx| {
                    let key = action.and_then(|action| viewer.upgrade()?.read(cx).shortcuts.display(action));
                    let label = key.map_or_else(|| label.into(), |key| format!("{label} ({key})").into());
                    cx.new(|_| Tip(label, chrome)).into()
                })
                .child(glyph(icon, if active { INK } else { MUTED }, chrome.px(14.)))
        };
        let row = div().flex().children(TOOLS.into_iter().take(count).enumerate().map(|(i, (action, icon))| {
            let tool = app_menu::tool(action, writable).unwrap();
            button(i, action.label(), Some(action), icon, self.tool == tool)
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, window, cx| {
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
        let fill = self.drawing_style.fill;
        let fill_label = match fill { Fill::None => "Fill: None", Fill::Semi => "Fill: Tint", Fill::Solid => "Fill: Solid" };
        let styles = div().flex().items_center().children(SWATCHES.into_iter().enumerate().map(|(i, (color, label))| {
            button(TOOLS.len() + i, label, None, Icon::Color(color, self.drawing_style.color == color), false)
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    viewer.choose_drawing_style(DrawingChange::Color(color), window, cx);
                }))
        })).child(divider()).child(button(TOOLS.len() + SWATCHES.len(), fill_label, None, Icon::Fill(fill), false)
            .on_mouse_down(MouseButton::Left, cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                viewer.choose_drawing_style(DrawingChange::Fill(viewer.drawing_style.fill.next()), window, cx);
            })));
        if wrap {
            bar = bar.flex_col().gap(px(2.));
        }
        bar.child(row).when(!wrap, |bar| bar.child(divider())).child(styles)
    }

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
