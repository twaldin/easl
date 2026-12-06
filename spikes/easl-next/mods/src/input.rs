use std::ops::Range;

use gpui::{
    Bounds, Context, CursorStyle, ElementInputHandler, EntityInputHandler, FocusHandle, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Pixels, Point,
    Render, ShapedLine, SharedString, Styled, TextAlign, TextRun, UTF16Selection, Window, canvas,
    div, fill, point, px, size,
};
use unicode_segmentation::UnicodeSegmentation;

pub struct Draft {
    pub focus: FocusHandle,
    text: String,
    selection: Range<usize>,
    marked: Option<Range<usize>>,
    color: Hsla,
    muted: Hsla,
    painted: Option<(Bounds<Pixels>, ShapedLine)>,
}

impl Draft {
    pub fn new(cx: &mut Context<Self>, color: Hsla, muted: Hsla) -> Self {
        Self {
            focus: cx.focus_handle(),
            text: String::new(),
            selection: 0..0,
            marked: None,
            color,
            muted,
            painted: None,
        }
    }

    pub fn restyle(&mut self, color: Hsla, muted: Hsla, cx: &mut Context<Self>) {
        self.color = color;
        self.muted = muted;
        cx.notify();
    }

    pub fn take(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<String> {
        if self.text.trim().is_empty() || self.marked.is_some() {
            return None;
        }
        self.selection = 0..0;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
        Some(std::mem::take(&mut self.text))
    }

    fn utf8(&self, offset: usize) -> usize {
        let mut units = 0;
        for (index, ch) in self.text.char_indices() {
            units += ch.len_utf16();
            if units > offset {
                return index;
            }
        }
        self.text.len()
    }

    fn utf16(&self, offset: usize) -> usize {
        self.text[..offset].encode_utf16().count()
    }

    fn resolve(&self, range: Option<Range<usize>>) -> Range<usize> {
        range
            .map(|range| self.utf8(range.start)..self.utf8(range.end))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone())
    }

    fn changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() || event.keystroke.modifiers != gpui::Modifiers::default() {
            return;
        }
        let before = || {
            self.text[..self.selection.start]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(index, _)| index)
        };
        let after = || {
            self.selection.end
                + self.text[self.selection.end..]
                    .graphemes(true)
                    .next()
                    .map_or(0, str::len)
        };
        let selected = !self.selection.is_empty();
        let caret = match event.keystroke.key.as_str() {
            "backspace" | "delete" => {
                let range = if selected {
                    self.selection.clone()
                } else if event.keystroke.key == "backspace" {
                    before()..self.selection.end
                } else {
                    self.selection.start..after()
                };
                let start = range.start;
                self.text.replace_range(range, "");
                start
            }
            "left" => {
                if selected {
                    self.selection.start
                } else {
                    before()
                }
            }
            "right" => {
                if selected {
                    self.selection.end
                } else {
                    after()
                }
            }
            "home" => 0,
            "end" => self.text.len(),
            _ => return,
        };
        self.selection = caret..caret;
        cx.stop_propagation();
        self.changed(window, cx);
    }
}

impl EntityInputHandler for Draft {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.resolve(Some(range));
        *actual = Some(self.utf16(range.start)..self.utf16(range.end));
        Some(self.text[range].into())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.utf16(self.selection.start)..self.utf16(self.selection.end),
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked
            .as_ref()
            .map(|range| self.utf16(range.start)..self.utf16(range.end))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        self.changed(window, cx);
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.resolve(range);
        let end = range.start + text.len();
        if text.contains(['\r', '\n']) {
            self.text
                .replace_range(range, &text.replace(['\r', '\n'], " "));
        } else {
            self.text.replace_range(range, text);
        }
        self.selection = end..end;
        self.marked = None;
        self.changed(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = self.resolve(range.clone()).start;
        self.replace_text_in_range(range, text, window, cx);
        let end = start + text.len();
        self.marked = (start != end).then_some(start..end);
        if let Some(selection) = selection {
            let offset = self.utf16(start);
            let len = self.utf16(end) - offset;
            self.selection = self.utf8(offset + selection.start.min(len))
                ..self.utf8(offset + selection.end.min(len));
        }
        self.changed(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (bounds, line) = self.painted.as_ref()?;
        if line.text.as_ref() != self.text {
            return None;
        }
        let left = line.x_for_index(self.utf8(range.start));
        let right = line.x_for_index(self.utf8(range.end));
        Some(Bounds::from_corners(
            point(bounds.left() + left, bounds.top()),
            point(bounds.left() + right, bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let (bounds, line) = self.painted.as_ref()?;
        (line.text.as_ref() == self.text)
            .then(|| self.utf16(line.closest_index_for_x(point.x - bounds.left())))
    }
}

impl Render for Draft {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let display: SharedString = if self.text.is_empty() {
            "Write a prompt…".into()
        } else {
            self.text.clone().into()
        };
        let color = if self.text.is_empty() {
            self.muted
        } else {
            self.color
        };
        let selection = self.selection.clone();
        let input = cx.entity();
        let focus = self.focus.clone();
        div()
            .track_focus(&self.focus)
            .min_w_0()
            .flex_1()
            .overflow_hidden()
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    if this.marked.is_none()
                        && !this.text.is_empty()
                        && let Some((bounds, line)) = &this.painted
                        && line.text.as_ref() == this.text
                    {
                        let caret = line.closest_index_for_x(event.position.x - bounds.left());
                        this.selection = caret..caret;
                    }
                    cx.notify();
                }),
            )
            .child(
                canvas(
                    move |_, window, _| {
                        let run = TextRun {
                            len: display.len(),
                            font: window.text_style().font(),
                            color,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        window
                            .text_system()
                            .shape_line(display, px(17.), &[run], None)
                    },
                    move |bounds, line, window, cx| {
                        let selected = selection.start != selection.end;
                        let focused = focus.is_focused(window);
                        let mut origin = bounds.origin;
                        let end = line.x_for_index(selection.end);
                        origin.x -= (end - bounds.size.width + px(3.)).max(px(0.));
                        if focused {
                            window.handle_input(
                                &focus,
                                ElementInputHandler::new(bounds, input.clone()),
                                cx,
                            );
                            if selected {
                                let start = line.x_for_index(selection.start);
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(origin.x + start.min(end), origin.y),
                                        size((end - start).abs(), bounds.size.height),
                                    ),
                                    gpui::rgba(0x7385ff55),
                                ));
                            }
                        }
                        line.paint(
                            origin,
                            bounds.size.height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        )
                        .expect("paint composer");
                        if focused && !selected {
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(origin.x + end, origin.y + px(4.)),
                                    size(px(2.), bounds.size.height - px(8.)),
                                ),
                                color,
                            ));
                        }
                        input.update(cx, |input, _| {
                            input.painted = Some((Bounds::new(origin, bounds.size), line))
                        });
                    },
                )
                .w_full()
                .h(px(28.)),
            )
    }
}
