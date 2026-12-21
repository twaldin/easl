use super::{Action, ChromeTextSize, Frame, Viewer, app_menu, ellipse, paint, pixels, point_in, polyline, stroke};
use crate::palette::{HAIRLINE, HIGHLIGHT, INK, MUTED, PANEL, drawing_color};
use easl_desktop::{DrawingChange, DrawingColor, Fill};
use gpui::{Canvas, Context, Div, MouseButton, PathBuilder, Render, SharedString, Window, canvas, div, prelude::*, px, rgb};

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

struct Layout {
    bounds: Frame,
    writable: bool,
    wrap: bool,
}

impl Viewer {
    fn drawing_toolbar_layout(&self, viewport: Frame) -> Option<Layout> {
        if self.hide_board_chrome || self.drawer || self.dialogs().into_iter().any(|open| open) {
            return None;
        }
        let writable = self.edit_scene().is_some();
        let unit = self.chrome_text().px(24.);
        let count = TOOLS.len();
        let wide = unit * (count + SWATCHES.len() + 1) as f32 + px(2. * GAP + 10.);
        let wrap = writable && f64::from(wide) + 24. > viewport.w;
        let width = if !writable { unit + px(10.) } else if wrap {
            unit * (SWATCHES.len() + 1) as f32 + px(GAP + 10.)
        } else { wide };
        let (w, h) = (f64::from(width), f64::from(unit) * if wrap { 2. } else { 1. } + if wrap { 12. } else { 10. });
        let bounds = Frame { x: viewport.x + (viewport.w - w) / 2., y: 12., w, h };
        (w <= viewport.w && bounds.y + h + 6. <= viewport.h).then_some(Layout { bounds, writable, wrap })
    }

    pub(super) fn view_below_toolbar(&self, viewport: Frame, shown: Frame) -> Option<Frame> {
        let toolbar = self.drawing_toolbar_layout(viewport)?.bounds;
        if !toolbar.intersects(shown) {
            return None;
        }
        let top = toolbar.y + toolbar.h;
        Some(Frame { y: top, h: viewport.h - top, ..viewport })
    }

    pub(super) fn drawing_toolbar(&self, viewport: Frame, cx: &Context<Self>) -> Option<Div> {
        let Layout { bounds, writable, wrap } = self.drawing_toolbar_layout(viewport)?;
        let chrome = self.chrome_text();
        let unit = chrome.px(24.);
        let count = if writable { TOOLS.len() } else { 1 };
        let button = |id: usize, label: SharedString, icon, active| {
            div().id(("drawing-tool", id)).size(unit).flex_none().rounded(px(5.))
                .cursor_pointer().when(active, |button| button.bg(rgb(HIGHLIGHT)))
                .hover(|button| button.bg(rgb(HIGHLIGHT)))
                .tooltip(move |_, cx| cx.new(|_| Tip(label.clone(), chrome)).into())
                .child(glyph(icon, if active { INK } else { MUTED }, f32::from(chrome.px(7.))))
        };
        let row = div().flex().children(TOOLS.into_iter().take(count).enumerate().map(|(i, (action, icon))| {
            let tool = app_menu::tool(action, writable).unwrap();
            let label = self.shortcuts.display(action).map_or_else(
                || SharedString::from(action.label()), |key| format!("{} ({key})", action.label()).into(),
            );
            button(i, label, icon, self.tool == tool)
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count == 1 {
                        viewer.leave_tile(window, cx);
                        viewer.set_tool(tool);
                        cx.notify();
                    }
                }))
        }));
        let mut bar = div().absolute().top(pixels(bounds.y)).left(pixels(bounds.x))
            .flex().items_center().p_1().rounded(px(8.)).border_1().border_color(rgb(HAIRLINE)).bg(rgb(PANEL))
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_: &gpui::MouseDownEvent, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_: &gpui::MouseDownEvent, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_: &gpui::MouseDownEvent, _, cx| cx.stop_propagation());
        if !writable {
            return Some(bar.child(row));
        }
        let divider = || div().w(px(GAP)).h(chrome.px(13.)).flex().justify_center()
            .child(div().w(px(1.)).h_full().bg(rgb(HAIRLINE)));
        let fill = self.drawing_style.fill;
        let fill_label = match fill { Fill::None => "Fill: None", Fill::Semi => "Fill: Tint", Fill::Solid => "Fill: Solid" };
        let style = div().flex().items_center().children(SWATCHES.into_iter().enumerate().map(|(i, (color, label))| {
            button(TOOLS.len() + i, label.into(), Icon::Color(color, self.drawing_style.color == color), false)
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count == 1 {
                        viewer.choose_drawing_style(DrawingChange::Color(color), window, cx);
                    }
                }))
        })).child(divider()).child(button(TOOLS.len() + SWATCHES.len(), fill_label.into(), Icon::Fill(fill), false)
            .on_mouse_down(MouseButton::Left, cx.listener(|viewer, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                if event.click_count == 1 {
                    viewer.choose_drawing_style(DrawingChange::Fill(viewer.drawing_style.fill.next()), window, cx);
                }
            })));
        if wrap {
            bar = bar.flex_col().gap(px(2.));
        }
        Some(bar.child(row).when(!wrap, |bar| bar.child(divider())).child(style))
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
