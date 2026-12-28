//! What a question looks like, on its tile and in its row of the drawer, and what a press on it
//! does. What the user composes for it is [`Answering`](crate::answering::Answering)'s.

use super::content_links::{links, web};
use super::file_open::media_link;
use super::note_editor::input_handler;
use super::question_text::{Drawn, Picked};
use super::scroll_bars::Bar;
use super::{
    BODY_ZOOM, ChromeTextSize, PREVIEW_LINE, TILE_HEADER, Viewer, ZoomText, bodied, drawing_toolbar::Tip, ellipse, paint,
    pixels, short_line, stroke, title_size,
};
use crate::answering::{Draft, Keys, Phase, Place};
use crate::palette::{
    ACCENT, BOARD, DONE, ERROR, FOCUS_RING, HAIRLINE, HIGHLIGHT, INK, MUTED, OUTLINE, PANEL, RAISED, STALE, rgb,
};
use crate::text_input::{self, LINES, TextInput};
use easl_desktop::{Ask, AskContext, AskOption, Asked, BoardObject, Closing, Ending, Frame, Outcome, Scene, rfc3339};
use gpui::{
    AnyElement, Bounds, Canvas, ClickEvent, Context, CursorStyle, Div, FontWeight, HighlightStyle, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, ScrollHandle, SharedString, Stateful, Task,
    UnderlineStyle, Window, canvas, div, fill, point, prelude::*, px, size,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The most of a question's text, and of an option's, that shows: laying out more on every frame
/// could hold up the window.
const QUESTION_BYTES: usize = 8 << 10;
const OPTION_BYTES: usize = 2 << 10;
/// How high the buttons under a question are, with the space around them.
const FOOTER: f32 = 48.;
const HOUR: i64 = 3600;

/// What the question tiles keep between frames.
#[derive(Default)]
pub(super) struct Questions {
    /// How far each tile whose question is taller than it has scrolled.
    scrolls: RefCell<HashMap<String, Scroll>>,
    /// The slider that the pointer holds.
    sliding: Option<(SharedString, Place)>,
    /// The closed questions being archived, each at the revision that it was asked for at, and why
    /// the host did not.
    archiving: HashMap<String, (u64, Option<String>)>,
    /// When a time that this frame shows reads otherwise.
    changes: Cell<Option<Instant>>,
    tick: Option<(Instant, Task<()>)>,
    /// The texts of each tile, for the pointer to select, and what it selected.
    pub(super) texts: RefCell<HashMap<String, Vec<Drawn>>>,
    pub(super) picked: Option<Picked>,
}

#[derive(Clone, Default)]
struct Scroll {
    handle: ScrollHandle,
    /// Which of the tile's items is its first option.
    options: usize,
    /// How large the tile was drawn as it scrolled there.
    zoom: f32,
    /// How far under its top it stays where it is as that changes. None: at its top.
    held: Option<f64>,
}

impl Questions {
    /// Scrolls the tile of `id` by `rows` of text, and says whether it moved.
    pub(super) fn scroll(&self, id: &str, rows: f64) -> bool {
        let scrolls = self.scrolls.borrow();
        let Some(Scroll { handle, .. }) = scrolls.get(id) else { return false };
        let at = handle.offset();
        let to = (at.y - pixels(rows * PREVIEW_LINE)).clamp(-handle.max_offset().y, px(0.));
        handle.set_offset(point(at.x, to));
        to != at.y
    }

    /// The scroll bar of the tile of `id`, which has `frame` on screen and is drawn at `zoom`.
    pub(super) fn bar(&self, id: &str, frame: Frame, zoom: f64) -> Option<Bar> {
        let scrolls = self.scrolls.borrow();
        let handle = &scrolls.get(id)?.handle;
        let (body, more) = (handle.bounds(), handle.max_offset().y);
        // It moves in all of its body but a little at each end.
        let ends = 4. * zoom;
        let [top, height] = [body.top(), body.size.height].map(|side| f64::from(f32::from(side)));
        let area = Frame { y: top + ends, h: height - 2. * ends, ..frame };
        (more >= px(2.) && area.h > 0.).then(|| {
            let [at, long] = thumb(handle, zoom as f32).map(|side| f64::from(f32::from(side)));
            Bar::right_of(area, zoom, [at - ends, long], f64::from(f32::from(more)) / PREVIEW_LINE)
        })
    }

    /// Has the tile of `id` keep what is `y` pixels under its title where it is as its text gets another size.
    pub(super) fn hold(&self, id: &str, y: f64) {
        if let Some(scroll) = self.scrolls.borrow_mut().get_mut(id) {
            scroll.held = Some(y);
        }
    }

    /// How much more there is of the question of `id` than its tile shows, at 100%.
    pub(super) fn overflow(&self, id: &str) -> f64 {
        self.scrolls.borrow().get(id).map_or(0., |scroll| {
            f64::from(f32::from(scroll.handle.max_offset().y)) / f64::from(scroll.zoom.max(f32::EPSILON))
        })
    }

    /// Whether `at` is on what shows of the tile `id`'s contents, and not on its title or its buttons.
    pub(super) fn shows(&self, id: &str, at: Point<Pixels>) -> bool {
        self.scrolls.borrow().get(id).is_some_and(|scroll| scroll.handle.bounds().contains(&at))
    }

    fn slides(&self, id: &str, place: Place) -> bool {
        self.sliding.as_ref().is_some_and(|(held, at)| held == id && *at == place)
    }

    /// The time shown reads otherwise in `seconds`.
    fn changes_in(&self, seconds: i64) {
        let at = Instant::now() + Duration::from_secs(seconds.max(1) as u64);
        self.changes.set(Some(self.changes.get().map_or(at, |first| first.min(at))));
    }
}

/// The time left until `end`, from `now`, once it is under an hour, and in how many seconds that
/// reads otherwise.
fn left(end: i64, now: i64) -> (Option<String>, Option<i64>) {
    match end - now {
        ..=0 => (Some("0s left".into()), None),
        left @ 1..60 => (Some(format!("{left}s left")), Some(1)),
        left @ 60..HOUR => (Some(format!("{}m left", left / 60)), Some(left % 60 + 1)),
        left => (None, Some(left - HOUR + 1)),
    }
}

/// How long ago `then` was, and in how many seconds that reads otherwise.
fn ago(then: i64, now: i64) -> (String, i64) {
    match (now - then).max(0) {
        past @ ..60 => ("now".into(), 60 - past),
        past @ 60..HOUR => (format!("{}m ago", past / 60), 60 - past % 60),
        past if past < 24 * HOUR => (format!("{}h ago", past / HOUR), HOUR - past % HOUR),
        past => (format!("{}d ago", past / (24 * HOUR)), 24 * HOUR - past % (24 * HOUR)),
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64)
}

/// What a question is called: who asks it, or asked it.
pub(super) fn asks(asked: &Asked<'_>) -> String {
    asked.asker.map_or_else(|| "Question".into(), |asker| {
        format!("{} {}", short_line(asker), if asked.open { "asks" } else { "asked" })
    })
}

fn cut(text: &str, bytes: usize) -> SharedString {
    if text.len() <= bytes {
        return text.to_owned().into();
    }
    format!("{}…", &text[..text.floor_char_boundary(bytes)]).into()
}

/// What a small mark draws in a square, from 0 to 2 each way.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Icon {
    Check,
    Cross,
    Dash,
    Clock,
    Tile,
    Link,
    File,
}

impl Icon {
    fn draw(self, side: Pixels, color: u32) -> Canvas<()> {
        canvas(|_, _, _| {}, move |bounds, (), window, _| {
            let half = side / 2.;
            let origin = bounds.center() - point(half, half);
            let at = |[x, y]: [f32; 2]| origin + point(half * x, half * y);
            let width = f32::from(side) * 0.11;
            let lines: &[&[[f32; 2]]] = match self {
                Self::Check => &[&[[0.3, 1.1], [0.8, 1.58], [1.72, 0.46]]],
                Self::Cross => &[&[[0.42, 0.42], [1.58, 1.58]], &[[1.58, 0.42], [0.42, 1.58]]],
                Self::Dash => &[&[[0.4, 1.], [1.6, 1.]]],
                Self::Clock => &[&[[1., 0.5], [1., 1.05], [1.38, 1.3]]],
                Self::Tile => &[
                    &[[0.3, 0.4], [1.7, 0.4], [1.7, 1.6], [0.3, 1.6], [0.3, 0.4]], &[[0.3, 0.82], [1.7, 0.82]],
                ],
                Self::Link => &[&[[0.45, 1.55], [1.55, 0.45]], &[[0.7, 0.45], [1.55, 0.45], [1.55, 1.3]]],
                Self::File => &[
                    &[[0.45, 0.25], [1.15, 0.25], [1.6, 0.7], [1.6, 1.75], [0.45, 1.75], [0.45, 0.25]],
                    &[[1.1, 0.3], [1.1, 0.75], [1.55, 0.75]],
                ],
            };
            let mut path = stroke(width);
            if self == Self::Clock {
                path = ellipse(path, at([0.2, 0.2]), [f32::from(side) * 0.8; 2], 0.);
            }
            for line in lines {
                path.move_to(at(line[0]));
                for &to in &line[1..] {
                    path.line_to(at(to));
                }
            }
            paint(window, path.build(), color);
        })
        .flex_none()
        .size(side)
    }
}

/// How large a question's parts draw: the text size of the app, times how large its tile draws.
#[derive(Clone, Copy)]
struct Sizes {
    chrome: ChromeTextSize,
    zoom: f32,
}

impl Sizes {
    fn px(self, base: f32) -> Pixels {
        self.chrome.px(base * self.zoom)
    }

    fn words(self, text: impl Into<SharedString>) -> ZoomText {
        ZoomText::new(text, self.zoom)
    }

    /// `item` with text of `base` px in lines `line` px high.
    fn text<T: Styled>(self, item: T, base: f32, line: f32, color: u32) -> T {
        item.text_size(self.px(base)).line_height(self.px(line)).text_color(rgb(color))
    }
}

/// The parts of a question from the top down, each with the space above it.
type Items = Vec<(f32, AnyElement)>;

/// How an open question gives way to its options where there is little room.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fit {
    /// The most rows of the question. With none the title bar has it.
    rows: usize,
    /// The options have a row each, without their reasons.
    tight: bool,
}

impl Fit {
    const WHOLE: Self = Self { rows: usize::MAX, tight: false };

    /// For `ask` in a body `room` high at 100% of its text, of which its buttons keep `kept`: its first
    /// options show, and the question has the rows that are left.
    fn new(ask: &Ask, room: f32, kept: f32) -> Self {
        /// How many options have to show.
        const FIRST: usize = 3;
        let rows = |tight: bool| {
            let options: f32 = ask.options.iter().take(FIRST).map(|option| {
                if tight { 34. } else if option.why.as_ref().is_some_and(|why| !why.is_empty()) { 58. } else { 44. }
            }).sum();
            ((room - kept - 12. - 4. - options) / 20.).floor()
        };
        let tight = !ask.options.is_empty() && rows(false) < 2.;
        Self { rows: rows(tight).max(0.) as usize, tight }
    }
}

/// One question as it draws now.
struct Card<'a, 'c> {
    id: SharedString,
    place: Place,
    sizes: Sizes,
    /// How wide its parts are at 100%, on a tile.
    room: Option<Pixels>,
    /// The texts so far, and what is selected of them. None: the pointer selects nothing.
    texts: Option<RefCell<Vec<Drawn>>>,
    picked: Option<&'a Picked>,
    cx: &'a Context<'c, Viewer>,
}

impl Card<'_, '_> {
    /// Text that has the width of a part but for `less` of it.
    fn words(&self, text: impl Into<SharedString>, less: f32) -> ZoomText {
        let text = text.into();
        let mut words = self.sizes.words(text.clone());
        if let Some(room) = self.room(less) {
            words = words.room(room);
        }
        let Some(texts) = &self.texts else { return words };
        let mut texts = texts.borrow_mut();
        let selected = self.picked.and_then(|picked| picked.part(texts.len(), text.len()));
        texts.push((text, words.shown()));
        words.selected(selected)
    }

    /// `item` with text that is there to be read, and so to be selected.
    fn text(&self, item: Div, base: f32, line: f32, color: u32) -> Div {
        self.sizes.text(item, base, line, color).when(self.texts.is_some(), |item| item.cursor(CursorStyle::IBeam))
    }

    fn room(&self, less: f32) -> Option<f32> {
        self.room.map(|room| f32::from(room - self.sizes.chrome.px(less)))
    }

    /// `item` as a control that does `act` once for each click, which reaches nothing below it.
    fn control(
        &self,
        item: Stateful<Div>,
        act: impl Fn(&mut Viewer, &str, &mut Window, &mut Context<Viewer>) + 'static,
    ) -> Stateful<Div> {
        let place = self.place;
        let (pressed, clicked) = (self.id.clone(), self.id.clone());
        item.on_mouse_down(MouseButton::Left, self.cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
            if viewer.over_question(&pressed, place, event.position, window) {
                cx.stop_propagation();
                if place == Place::Tile {
                    viewer.question_press(event, false, window, cx);
                }
            }
        }))
        .on_click(self.cx.listener(move |viewer, event: &ClickEvent, window, cx| {
            // A double click is one press: it cannot both keep an answer and send it.
            if let ClickEvent::Mouse(event) = event
                && event.down.click_count == 1
                && viewer.over_question(&clicked, place, event.down.position, window)
                && viewer.over_question(&clicked, place, event.up.position, window)
                && !viewer.selects_words()
            {
                cx.stop_propagation();
                viewer.enter_question(&clicked, place, window, cx);
                act(viewer, &clicked, window, cx);
                cx.notify();
            }
        }))
    }

    fn button(
        &self,
        label: impl Into<SharedString>,
        (primary, enabled): (bool, bool),
        act: impl Fn(&mut Viewer, &str, &mut Window, &mut Context<Viewer>) + 'static,
    ) -> Stateful<Div> {
        let (label, sizes) = (label.into(), self.sizes);
        let ink = match (primary, enabled) {
            (true, true) => BOARD,
            (false, true) => INK,
            (_, false) => MUTED,
        };
        let button = sizes
            .text(div().id(if primary { "primary" } else { "secondary" }), 13., 20., ink)
            .role(Role::Button)
            .aria_label(label.clone())
            .flex_none()
            .flex()
            .justify_center()
            // Room for each of the words that the button may turn to.
            .min_w(sizes.px(if primary { 112. } else { 96. }))
            .px(sizes.px(12.))
            .py(sizes.px(4.))
            .rounded(sizes.px(6.))
            // Only the one that sends has a surface of its own.
            .when(primary, |button| button.bg(rgb(if enabled { INK } else { RAISED })))
            .font_weight(FontWeight::MEDIUM)
            .child(sizes.words(label));
        if enabled {
            let button = if primary { button } else { button.hover(|button| button.bg(rgb(HIGHLIGHT))) };
            self.control(button.cursor_pointer(), act)
        } else {
            // It still keeps a press from what lies below it.
            self.control(button, |_, _, _, _| {})
        }
    }

    /// The question's text, whole and wrapped, its web links live.
    fn question(&self, text: &str, rows: usize, viewer: &Viewer) -> AnyElement {
        let text = cut(text, QUESTION_BYTES);
        let words = self.words(text.clone(), 0.).rows(rows);
        // What is cut here is whole under the pointer.
        let (whole, size) = (text.clone(), self.sizes.chrome.px(12.));
        let tells = rows != usize::MAX && !viewer.selects_words();
        let told = move |question: Stateful<Div>| question.when(tells, |question| {
            question.tooltip(move |_, cx| cx.new(|_| Tip(whole.clone(), size)).into())
        });
        if !text.contains("://") {
            return told(div().id("question").child(words)).into_any_element();
        }
        let ranges: Vec<_> = links(&text, false)
            .filter(|link| web(link))
            .map(|link| {
                let start = link.as_ptr() as usize - text.as_ptr() as usize;
                start..start + link.len()
            })
            .collect();
        let live = HighlightStyle {
            color: Some(rgb(ACCENT).into()),
            underline: Some(UnderlineStyle { thickness: px(1.), color: None, wavy: false }),
            ..Default::default()
        };
        let words = words.highlights(ranges.iter().map(|range| (range.clone(), live)).collect());
        if viewer.dialogs().into_iter().any(|open| open) {
            return words.into_any_element();
        }
        let words = words.links(ranges.clone());
        let (shown, id) = (words.shown(), self.id.clone());
        told(div().id("question").role(Role::Label).aria_value(text.clone()).child(words))
            .on_click(self.cx.listener(move |viewer, event: &ClickEvent, window, cx| {
                let ClickEvent::Mouse(event) = event else { return };
                let link = |at| {
                    let at = shown.index(at)?;
                    ranges.iter().find(|range| range.contains(&at))
                };
                // The press took hold of the tile: one that moved it is no click.
                if let Some(range) = link(event.down.position)
                    && link(event.up.position) == Some(range)
                    && !viewer.moving_tile()
                {
                    viewer.open_link(&text[range.clone()], &id, event.up.modifiers.alt, window, cx);
                }
            }))
            .into_any_element()
    }

    fn option(
        &self, viewer: &Viewer, ask: &Ask, index: usize, option: &AskOption, draft: Option<&Draft>, tight: bool,
    ) -> Stateful<Div> {
        /// What the edge, the space at the sides and the key take of an option's width.
        const BESIDE: f32 = 2. + 16. + 20. + 8.;
        let sizes = self.sizes;
        let picked = draft.is_some_and(|draft| draft.picked(ask) == Some(index));
        let live = viewer.can_answer() && !draft.is_some_and(Draft::busy);
        let label = cut(&option.label, OPTION_BYTES);
        let row = div()
            .id(("option", index))
            .role(Role::RadioButton)
            .aria_label(label.clone())
            .aria_selected(picked)
            .flex()
            .items_start()
            .gap(sizes.px(8.))
            .px(sizes.px(8.))
            .py(sizes.px(if tight { 4. } else { 8. }))
            .rounded(sizes.px(6.))
            .border_1()
            .border_color(rgb(if picked { INK } else { RAISED }))
            .bg(rgb(if picked { HIGHLIGHT } else { RAISED }))
            .child(
                sizes.text(div(), 11., 20., if picked { BOARD } else { MUTED })
                    .flex_none()
                    .flex()
                    .justify_center()
                    .size(sizes.px(20.))
                    .rounded(sizes.px(4.))
                    .bg(rgb(if picked { INK } else { PANEL }))
                    .font_weight(FontWeight::MEDIUM)
                    // The keys that pick reach nine.
                    .when(index < 9, |key| key.child(sizes.words(DIGITS[index]))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x(sizes.px(8.))
                            .child(sizes.text(div(), 13., 18., INK).max_w_full().font_weight(FontWeight::MEDIUM)
                                .child(self.words(label, BESIDE)))
                            .when(option.recommended, |line| {
                                line.child(
                                    sizes.text(div(), 11., 18., ACCENT)
                                        .flex_none()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(sizes.words("Recommended")),
                                )
                            }),
                    )
                    .children(option.why.as_deref().filter(|why| !tight && !why.is_empty()).map(|why| {
                        sizes.text(div(), 12., 16., MUTED).child(self.words(cut(why, OPTION_BYTES), BESIDE))
                    })),
            );
        if !live {
            return self.control(row, |_, _, _, _| {});
        }
        let option = option.id.clone();
        self.control(
            row.cursor_pointer().when(!picked, |row| row.hover(|row| row.bg(rgb(HIGHLIGHT)).border_color(rgb(HIGHLIGHT)))),
            move |viewer, ask, _, _| viewer.click_option(ask, &option),
        )
    }

    /// What the question is about, each a chip that opens it.
    fn context(&self, scene: &Scene, ask: &Ask) -> Option<Div> {
        let sizes = self.sizes;
        (!ask.context.is_empty()).then(|| {
            div().flex().flex_wrap().gap(sizes.px(4.)).children(ask.context.iter().enumerate().map(|(index, item)| {
                let (label, live) = context_chip(scene, item);
                let icon = match item {
                    AskContext::Object(_) => Icon::Tile,
                    AskContext::Url(_) => Icon::Link,
                    AskContext::Path(..) => Icon::File,
                };
                let label = SharedString::from(label);
                let ink = if live { INK } else { MUTED };
                let tip = (label.clone(), sizes.chrome.px(11.));
                let chip = sizes
                    .text(div().id(("context", index)), 11., 16., ink)
                    .role(Role::Link)
                    .aria_label(label.clone())
                    .max_w_full()
                    .flex()
                    .items_center()
                    .gap(sizes.px(4.))
                    .px(sizes.px(8.))
                    .py(sizes.px(3.))
                    .rounded(sizes.px(4.))
                    .bg(rgb(RAISED))
                    .child(icon.draw(sizes.px(11.), MUTED))
                    .child(div().min_w_0().truncate().child(sizes.words(label)))
                    .tooltip(move |_, cx| cx.new(|_| Tip(tip.0.clone(), tip.1)).into());
                if live {
                    self.control(
                        chip.cursor_pointer().hover(|chip| chip.bg(rgb(HIGHLIGHT))),
                        move |viewer, ask, window, cx| viewer.open_context(ask, index, window, cx),
                    )
                } else {
                    self.control(chip, |_, _, _, _| {})
                }
            }))
        })
    }

    /// How sure the user is: unsaid until they press the slider, and unsaid again with its cross.
    fn confidence(&self, ask: &Ask, draft: Option<&Draft>, live: bool) -> Div {
        let sizes = self.sizes;
        let sure = draft.and_then(|draft| draft.confidence(ask));
        let value: SharedString = sure.map_or(SharedString::new_static("–"), |sure| format!("{sure}%").into());
        let clear = div()
            .id("unsure")
            .role(Role::Button)
            .aria_label("Clear confidence")
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(sizes.px(20.))
            .rounded(sizes.px(4.));
        let clear = if sure.is_some() && live {
            self.control(
                clear.cursor_pointer().hover(|clear| clear.bg(rgb(HIGHLIGHT))).child(Icon::Cross.draw(sizes.px(11.), MUTED)),
                |viewer, ask, _, _| viewer.set_confidence(ask, None),
            )
        } else {
            clear
        };
        div()
            .flex()
            .items_center()
            .gap(sizes.px(12.))
            .h(sizes.px(24.))
            .child(sizes.text(div(), 12., 16., MUTED).flex_none().child(sizes.words("Confidence")))
            .child(
                div()
                    .id("confidence")
                    .role(Role::Slider)
                    .aria_label("Confidence")
                    .when_some(sure, |slider, sure| slider.aria_numeric_value(sure.into()))
                    .aria_min_numeric_value(0.)
                    .aria_max_numeric_value(100.)
                    .flex_1()
                    .h_full()
                    .child(self.slider(sure, live)),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(
                        sizes.text(div(), 12., 16., if sure.is_some() { INK } else { MUTED })
                            .w(sizes.px(36.))
                            .flex()
                            .justify_end()
                            .child(sizes.words(value)),
                    )
                    .child(clear),
            )
    }

    fn slider(&self, sure: Option<u8>, live: bool) -> Canvas<gpui::Hitbox> {
        let (viewer, id, place) = (self.cx.entity(), self.id.clone(), self.place);
        let (knob, line) = (self.sizes.px(12.), self.sizes.px(4.));
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
            move |bounds, hitbox, window, _| {
                let middle = bounds.center().y;
                let (from, width) = (bounds.left() + knob / 2., bounds.size.width - knob);
                let at = from + width * (f32::from(sure.unwrap_or(50)) / 100.);
                let bar = |to: Pixels| Bounds::new(point(from, middle - line / 2.), size(to - from, line));
                window.paint_quad(fill(bar(from + width), rgb(RAISED)).corner_radii(line / 2.));
                if sure.is_some() {
                    window.paint_quad(fill(bar(at), rgb(INK)).corner_radii(line / 2.));
                }
                let round = Bounds::centered_at(point(at, middle), size(knob, knob));
                window.paint_quad(
                    fill(round, rgb(if sure.is_some() { INK } else { RAISED }))
                        .corner_radii(knob / 2.)
                        .border_widths(px(if sure.is_some() { 0. } else { 1. }))
                        .border_color(rgb(MUTED)),
                );
                if !live {
                    return;
                }
                window.set_cursor_style(gpui::CursorStyle::PointingHand, &hitbox);
                let sure_at = move |at: Point<Pixels>| f64::from((at.x - from) / width.max(px(1.)));
                window.on_mouse_event({
                    let (viewer, id) = (viewer.clone(), id.clone());
                    move |event: &MouseDownEvent, phase, window, cx| {
                        if phase.bubble() && event.button == MouseButton::Left && hitbox.is_hovered(window) {
                            viewer.update(cx, |viewer, cx| {
                                if viewer.over_question(&id, place, event.position, window) {
                                    cx.stop_propagation();
                                    viewer.enter_question(&id, place, window, cx);
                                    viewer.questions.sliding = Some((id.clone(), place));
                                    viewer.set_confidence(&id, Some(sure_at(event.position)));
                                    cx.notify();
                                }
                            });
                        }
                    }
                });
                window.on_mouse_event({
                    let (viewer, id) = (viewer.clone(), id.clone());
                    move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase.bubble() && viewer.read(cx).questions.slides(&id, place) {
                            viewer.update(cx, |viewer, cx| {
                                if event.dragging() {
                                    viewer.set_confidence(&id, Some(sure_at(event.position)));
                                } else {
                                    viewer.questions.sliding = None;
                                }
                                cx.notify();
                            });
                        }
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase.bubble() && viewer.read(cx).questions.slides(&id, place) {
                        viewer.update(cx, |viewer, _| viewer.questions.sliding = None);
                    }
                });
            },
        )
        .size_full()
    }

    fn note(&self, viewer: &Viewer, ask: &Ask, draft: Option<&Draft>) -> Stateful<Div> {
        let sizes = self.sizes;
        let typing = viewer.answering.typing_at(&ask.id, self.place);
        let busy = draft.is_some_and(Draft::busy);
        let none = TextInput::new(String::new(), LINES);
        let note = draft.map_or(&none, |draft| draft.note.input());
        let label = if ask.options.is_empty() { "Answer" } else { "Note" };
        // Only what shows around the caret: laying out the whole of a long paste on every frame
        // would hold up the window. The answer takes all of it.
        let composing = (typing && !busy).then(|| viewer.answering.composition().composing()).flatten();
        let text = text_input::render_zoomed(note, composing, typing, label, (sizes.zoom, self.room(18.)));
        let field = sizes
            .text(div().id("note"), 13., 18., INK)
            .role(Role::TextInput)
            .aria_label(label)
            .relative()
            // Where nothing is offered to pick, the text is the answer, and has room for one.
            .min_h(sizes.px(if ask.options.is_empty() { 68. } else { 32. }))
            .px(sizes.px(8.))
            .py(sizes.px(6.))
            .rounded(sizes.px(6.))
            .border_1()
            .border_color(rgb(if typing { FOCUS_RING } else { HAIRLINE }))
            .bg(rgb(PANEL))
            .child(text);
        if busy {
            return self.control(field, |_, _, _, _| {});
        }
        self.control(field.cursor(gpui::CursorStyle::IBeam), |viewer, ask, _, _| viewer.click_note(ask))
            .when(typing, |field| field.child(input_handler(self.cx)))
    }

    /// What stands in the way of the answer, if anything does, beside the buttons, which it does
    /// not move as it comes and goes.
    fn footer(&self, viewer: &Viewer, ask: &Ask, draft: Option<&Draft>) -> Div {
        let sizes = self.sizes;
        let review = viewer.answering.review(ask);
        let busy = draft.is_some_and(Draft::busy);
        let dismissed = draft.is_some_and(Draft::dismissed);
        let says = match draft.map(|draft| &draft.phase) {
            _ if review.is_some() => review.map(|review| (review.notice().into(), STALE)),
            _ if viewer.answering.pasting(&ask.id) => Some(("Waiting for the clipboard".into(), MUTED)),
            Some(Phase::Failed(problem)) => Some((SharedString::from(problem.clone()), ERROR)),
            _ => None,
        };
        let sent = draft.is_some_and(|draft| matches!(draft.phase, Phase::Sent));
        let answer = match (review, busy && !dismissed, sent) {
            (Some(_), ..) => "Keep answer",
            (_, true, true) => "Answered",
            (_, true, false) => "Sending",
            _ => "Answer",
        };
        let dismiss = match (dismissed, sent) {
            (true, true) => "Dismissed",
            (true, false) => "Dismissing",
            _ => "Dismiss",
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(sizes.px(8.))
            .children(says.map(|(text, color)| {
                sizes.text(div(), 11., 14., color).flex_1().min_w(sizes.px(80.)).child(sizes.words(text))
            }))
            .child(self.button(dismiss, (false, !busy), |viewer, ask, window, cx| viewer.dismiss(ask, window, cx)))
            .child(self.button(
                answer,
                (true, review.is_some() || viewer.answering.can_send(ask)),
                |viewer, ask, window, cx| viewer.confirm(ask, window, cx),
            ))
    }

    /// Who asks, and what the title bar of the question's tile says at the right.
    fn asker(sizes: Sizes, asked: &Asked<'_>, right: Option<AnyElement>) -> (SharedString, Option<AnyElement>) {
        let model = asked.model.map(|model| div().min_w_0().truncate().child(sizes.words(short_line(model))));
        let words = (model.is_some() || right.is_some()).then(|| {
            sizes.text(div(), 11., 16., MUTED).flex().items_center().gap(px(8. * sizes.zoom))
                .children(model).children(right.map(|right| div().flex_none().child(right))).into_any_element()
        });
        (asks(asked).into(), words)
    }

    /// Who asks, and at the right how the question stands.
    fn heading(sizes: Sizes, asked: &Asked<'_>, right: Option<AnyElement>) -> Div {
        let natural = sizes.chrome.px(12.);
        let title = title_size(natural, sizes.zoom);
        sizes
            .text(div(), 11., 16., MUTED)
            .flex()
            .items_center()
            .gap(px(8. * sizes.zoom))
            .child(
                div()
                    .text_size(title)
                    .line_height(gpui::relative(16. / 12.))
                    .text_color(rgb(INK))
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(ZoomText::new(asks(asked), title / natural)),
            )
            .children(asked.model.map(|model| div().min_w_0().truncate().child(sizes.words(short_line(model)))))
            .child(div().flex_1())
            .children(right.map(|right| div().flex_none().child(right)))
    }
}

const DIGITS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];

/// Each item is as wide as what holds it, and keeps its height when that is too short for all.
fn stacked(items: Items, sizes: Sizes) -> impl Iterator<Item = Div> {
    items.into_iter().map(move |(space, item)| div().flex_none().w_full().pt(sizes.px(space)).child(item))
}

/// Where the bar of what `scroll` holds is, from the top of its body, and how long, on a tile drawn at `zoom`.
fn thumb(scroll: &ScrollHandle, zoom: f32) -> [Pixels; 2] {
    let (body, more) = (scroll.bounds(), scroll.max_offset().y);
    let room = body.size.height - px(8. * zoom);
    let long = (room * (body.size.height / (body.size.height + more))).max(px(16. * zoom)).min(room);
    [px(4. * zoom) + (room - long) * (-scroll.offset().y / more), long]
}

/// Over a tile drawn at `zoom`: where its body has scrolled to, and a line where it goes on below, if
/// it is taller than there is room for. It draws after the body, which this frame has laid out.
fn overflow(scroll: ScrollHandle, zoom: f32) -> Canvas<()> {
    canvas(|_, _, _| {}, move |tile, (), window, _| {
        let (body, more) = (scroll.bounds(), scroll.max_offset().y);
        // Whole pixels can make its parts a little taller than its room.
        if more < px(2.) {
            return;
        }
        if body.bottom() < tile.bottom() {
            let line = Bounds::new(point(tile.left(), body.bottom()), size(tile.size.width, px(1.)));
            window.paint_quad(fill(line, rgb(HAIRLINE)));
        }
        let [at, length] = thumb(&scroll, zoom);
        let px = |length: f32| px(length * zoom);
        let thumb = Bounds::new(point(tile.right() - px(6.), body.top() + at), size(px(3.), length));
        window.paint_quad(fill(thumb, rgb(OUTLINE)).corner_radii(px(1.5)));
    })
    .absolute()
    .inset_0()
}

/// What a chip says of `item`, and whether a click opens it.
fn context_chip(scene: &Scene, item: &AskContext) -> (String, bool) {
    match item {
        AskContext::Object(id) => match scene.ask_context_target(id) {
            Some((title, frame)) => (short_line(title), frame.is_some()),
            None => (format!("{} (gone)", short_line(id)), false),
        },
        AskContext::Url(url) => {
            let short = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
            (short_line(short.trim_end_matches('/')), web(url))
        }
        AskContext::Path(path, None) => (short_line(path), true),
        AskContext::Path(path, Some((first, last))) if first == last => (format!("{}:{first}", short_line(path)), true),
        AskContext::Path(path, Some((first, last))) => (format!("{}:{first}-{last}", short_line(path)), true),
    }
}

/// How a question closed, as a mark, a word and a color.
fn ending(outcome: &Outcome) -> (Icon, &'static str, u32) {
    match (outcome.ending, outcome.correct.filter(|_| outcome.right.is_some())) {
        (Ending::Answered, None) => (Icon::Check, "Answered", DONE),
        (Ending::Answered, Some(true)) => (Icon::Check, "Right", DONE),
        (Ending::Answered, Some(false)) => (Icon::Cross, "Wrong", ERROR),
        (Ending::Cancelled, _) => (Icon::Dash, "Cancelled", MUTED),
        (Ending::Expired, _) => (Icon::Clock, "Expired", MUTED),
    }
}

impl Viewer {
    /// One open question, whole, and what the user composes for it, for a row of the drawer: it
    /// fills its parent's width, and has no padding or edge of its own.
    pub(super) fn question_card(&self, ask: &Ask, place: Place, cx: &mut Context<Self>) -> Div {
        let sizes = Sizes { chrome: self.chrome_text(), zoom: 1. };
        let card = Card { id: ask.id.clone().into(), place, sizes, room: None, texts: None, picked: None, cx };
        let Some(scene) = &self.scene else { return div() };
        let id = SharedString::from(format!("question {}", ask.id));
        let can_answer = self.can_answer();
        div().child(
            div()
                .id(id)
                .flex()
                .flex_col()
                .child(Card::heading(sizes, &Asked::from(ask), self.time_left(ask, sizes)))
                .child(div().h(sizes.px(8.)))
                .children(stacked(self.question_items(&card, scene, ask, Fit::WHOLE).0, sizes))
                .when(can_answer, |body| {
                    body.child(card.footer(self, ask, self.answering.draft(&ask.id)).pt(sizes.px(12.)))
                }),
        )
    }

    /// The parts of an open question from its text to its note, and which of them is its first
    /// option.
    fn question_items(&self, card: &Card<'_, '_>, scene: &Scene, ask: &Ask, fit: Fit) -> (Items, usize) {
        let draft = self.answering.draft(&ask.id);
        let live = self.can_answer() && !draft.is_some_and(Draft::busy);
        let mut items = Vec::with_capacity(ask.options.len() + 4);
        if fit.rows > 0 {
            items.push((
                0.,
                card.text(div(), 15., 20., INK)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(card.question(&ask.question, fit.rows, self))
                    .into_any_element(),
            ));
        }
        let context = card.context(scene, ask).map(|context| (8., context.into_any_element()));
        // What it is about comes after the options where these have little room.
        let (before, after) = if fit.tight { (None, context) } else { (context, None) };
        items.extend(before);
        let first = items.len();
        items.extend(ask.options.iter().enumerate().map(|(index, option)| {
            let space = match index {
                0 if first == 0 => 0.,
                0 => if fit.tight { 6. } else { 10. },
                _ => if fit.tight { 4. } else { 6. },
            };
            (space, card.option(self, ask, index, option, draft, fit.tight).into_any_element())
        }));
        items.extend(after);
        if ask.ask_confidence && self.can_answer() {
            items.push((8., card.confidence(ask, draft, live).into_any_element()));
        }
        if self.can_answer() {
            items.push((8., card.note(self, ask, draft).into_any_element()));
        }
        (items, first)
    }

    fn time_left(&self, ask: &Ask, sizes: Sizes) -> Option<AnyElement> {
        let (text, next) = left(rfc3339(ask.expires_at.as_deref()?)?, now());
        if let Some(next) = next {
            self.questions.changes_in(next);
        }
        text.map(|text| {
            div().flex().items_center().gap(px(4. * sizes.zoom)).text_color(rgb(STALE))
                .child(Icon::Clock.draw(sizes.px(12.), STALE))
                .child(sizes.words(text))
                .into_any_element()
        })
    }

    /// What the tile of the question `object` shows under its title bar, drawn at `frame` on screen,
    /// and what the bar says: who asks, and how the question stands. None where the tile is too small.
    pub(super) fn question_tile(
        &self, scene: &Scene, object: &BoardObject, frame: Frame, zoom: f64, cx: &mut Context<Self>,
    ) -> Option<(Div, (SharedString, Option<AnyElement>))> {
        if !bodied(frame, zoom) {
            return None;
        }
        let title = Sizes { chrome: self.chrome_text(), zoom: zoom as f32 };
        let sizes = Sizes { zoom: (zoom * object.content_zoom) as f32, ..title };
        let natural_pad = if frame.w / zoom < 300. - 1e-6 { 12. } else { 16. };
        let room = pixels((frame.w / zoom - 2.) / object.content_zoom) - sizes.chrome.px(2. * natural_pad);
        let card = Card {
            id: object.id.clone().into(), place: Place::Tile, sizes, room: Some(room),
            texts: (self.tool == super::Tool::Select).then(RefCell::default), picked: self.picked_on(&object.id, object.rev), cx,
        };
        let ask = scene.asks.iter().find(|ask| ask.id == object.id);
        // The buttons stay in view while there is room for some of the question above them.
        let pins = pixels(frame.h) >= sizes.px(144.);
        let (heading, items, first, footer) = if let Some(ask) = ask {
            let room = pixels(frame.h - TILE_HEADER * zoom - 2.) / sizes.px(1.);
            let fit = Fit::new(ask, room, if pins && self.can_answer() { FOOTER } else { 0. });
            let (items, first) = self.question_items(&card, scene, ask, fit);
            let footer = self.can_answer().then(|| card.footer(self, ask, self.answering.draft(&ask.id)));
            let asked = Asked::from(ask);
            let (asker, words) = Card::asker(title, &asked, self.time_left(ask, title));
            let asker = if fit.rows == 0 { format!("{asker}: {}", short_line(&ask.question)).into() } else { asker };
            ((asker, words), items, first, footer)
        } else {
            let asked = scene.asked(object)?;
            let outcome = asked.outcome?;
            let (items, footer) = self.closed_items(&card, scene, object, &asked, outcome);
            (Card::asker(title, &asked, Some(self.closed_mark(outcome, title))), items, 0, footer)
        };
        let scroll = {
            let mut scrolls = self.questions.scrolls.borrow_mut();
            let scroll = scrolls.entry(object.id.clone()).or_default();
            scroll.options = first;
            // It stays at the same part of the question as the tile grows and shrinks.
            let before = std::mem::replace(&mut scroll.zoom, sizes.zoom);
            let held = px(scroll.held.take().unwrap_or_default() as f32);
            if before != sizes.zoom && before != 0. {
                let at = scroll.handle.offset();
                if self.answering.typing_at(&object.id, Place::Tile) && at.y <= px(1.) - scroll.handle.max_offset().y {
                    // The note is at the end, and stays in view while it is typed.
                    scroll.handle.scroll_to_bottom();
                } else {
                    let y = (at.y - held) * (sizes.zoom / before) + held;
                    scroll.handle.set_offset(point(at.x, y.min(px(0.))));
                }
            }
            scroll.handle.clone()
        };
        if let Some(texts) = card.texts {
            self.questions.texts.borrow_mut().insert(object.id.clone(), texts.into_inner());
        }
        let pad = sizes.px(natural_pad);
        let (pinned, last) = if pins { (footer, None) } else { (None, footer) };
        Some((
            div()
                .absolute()
                .top(pixels(1. + TILE_HEADER * zoom))
                .left(px(1.))
                .right(px(1.))
                .bottom(px(1.))
                .child(
                    div()
                        .id(card.id.clone())
                        .size_full()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .id("body")
                                .min_h_0()
                                .flex()
                                .flex_col()
                                .overflow_hidden()
                                .track_scroll(&scroll)
                                .px(pad)
                                .pt(sizes.px(if items.len() > first && first == 0 { 8. } else { 12. }))
                                .pb(sizes.px(4.))
                                .children(stacked(items, sizes))
                                .children(last.map(|footer| footer.flex_none().w_full().pt(sizes.px(8.)).pb(sizes.px(8.)))),
                        )
                        .children(pinned.map(|footer| footer.flex_none().px(pad).pt(sizes.px(8.)).pb(sizes.px(12.))))
                        .child(overflow(scroll, zoom as f32)),
                ),
            heading,
        ))
    }

    /// Another for each thing that the tile of a closed question shows besides its own contents. None for an open one,
    /// which changes with what the user picks and types.
    pub(super) fn closed_question_key(&self, scene: &Scene, object: &BoardObject) -> Option<u64> {
        let asked = scene.asked(object)?;
        let outcome = asked.outcome?;
        let now = now();
        let until = outcome.at.map(|at| {
            let (_, next) = ago(at, now);
            self.questions.changes_in(next);
            now + next
        });
        let by = outcome.by.as_deref().and_then(|tile| scene.terminal(tile));
        let scrolled = self.questions.scrolls.borrow().get(&object.id).map_or(0., |scroll| f32::from(scroll.handle.offset().y));
        let notice = self.link_notice.as_ref().filter(|(id, _)| id == &object.id).map(|(_, message)| message);
        let mut hasher = DefaultHasher::new();
        (asks(&asked), asked.model.map(short_line), by.map(|by| short_line(by.title())), object.author_name(scene)).hash(&mut hasher);
        (until, scrolled.to_bits(), self.can_answer(), self.questions.archiving.get(&object.id), notice).hash(&mut hasher);
        self.picked_on(&object.id, object.rev).map(Picked::key).hash(&mut hasher);
        Some(hasher.finish())
    }

    /// How a question closed, and when.
    fn closed_mark(&self, outcome: &Outcome, sizes: Sizes) -> AnyElement {
        let (icon, word, color) = ending(outcome);
        let space = px(4. * sizes.zoom);
        div().flex().items_center().gap(space)
            .child(icon.draw(sizes.px(12.), color))
            .child(div().text_color(rgb(if color == MUTED { MUTED } else { INK })).child(sizes.words(word)))
            .into_any_element()
    }

    /// A closed question: what was asked, what the answer was, and what the right one is.
    fn closed_items(
        &self, card: &Card<'_, '_>, scene: &Scene, object: &BoardObject, asked: &Asked<'_>, outcome: &Outcome,
    ) -> (Items, Option<Div>) {
        let sizes = card.sizes;
        let option = |id: Option<&String>| id.and_then(|id| asked.options.iter().find(|option| option.id == *id));
        let answered = outcome.ending == Ending::Answered;
        let mut items = vec![(
            0.,
            card.text(div(), 13., 18., if answered { MUTED } else { INK })
                .child(card.question(object.preview().unwrap_or_default(), usize::MAX, self))
                .into_any_element(),
        )];
        let pick = option(outcome.option.as_ref());
        // An answer to an option that has gone still says which.
        let label = pick.map(|option| option.label.as_str()).or(outcome.option.as_deref());
        let right = option(outcome.right.as_ref());
        let graded = outcome.correct.filter(|_| right.is_some());
        items.extend(label.map(|label| {
            let why = pick.and_then(|option| option.why.as_deref()).filter(|why| graded == Some(true) && !why.is_empty());
            let answer = div()
                .child(
                    card.text(div(), 15., 20., INK).font_weight(FontWeight::SEMIBOLD)
                        .child(card.words(cut(label, OPTION_BYTES), 0.)),
                )
                .children(why.map(|why| card.text(div(), 12., 16., MUTED).child(card.words(cut(why, OPTION_BYTES), 0.))));
            (8., answer.into_any_element())
        }));
        items.extend(right.filter(|_| graded == Some(false)).map(|right| {
            // What the space at the sides and the mark take of its width.
            const BESIDE: f32 = 16. + 12. + 8.;
            let row = div()
                .flex()
                .items_start()
                .gap(sizes.px(8.))
                .px(sizes.px(8.))
                .py(sizes.px(6.))
                .rounded(sizes.px(6.))
                .bg(rgb(PANEL))
                .child(div().flex_none().pt(sizes.px(3.)).child(Icon::Check.draw(sizes.px(12.), DONE)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            card.text(div(), 13., 18., INK)
                                .font_weight(FontWeight::MEDIUM)
                                .child(card.words(cut(&right.label, OPTION_BYTES), BESIDE)),
                        )
                        .children(right.why.as_deref().filter(|why| !why.is_empty()).map(|why| {
                            card.text(div(), 12., 16., MUTED).child(card.words(cut(why, OPTION_BYTES), BESIDE))
                        })),
                );
            (8., row.into_any_element())
        }));
        items.extend(outcome.note.as_deref().map(|note| {
            let note = card.text(div(), 13., 18., INK)
                .pl(sizes.px(8.))
                .border_l_2()
                .border_color(rgb(HAIRLINE))
                .child(card.words(cut(note.trim(), QUESTION_BYTES), 10.));
            (8., note.into_any_element())
        }));
        // Of the other endings the title bar says which it was.
        let by = answered.then(|| match outcome.by.as_deref() {
            None => "Answered by you".to_owned(),
            Some(tile) => {
                let name = scene.terminal(tile).map_or_else(|| "an agent".into(), |terminal| short_line(terminal.title()));
                format!("Answered by {name}")
            }
        });
        let when = outcome.at.map(|at| {
            let (text, next) = ago(at, now());
            self.questions.changes_in(next);
            text
        });
        let sure = outcome.confidence.map(|sure| format!("{sure}% sure"));
        let archiving = self.questions.archiving.get(&object.id).filter(|(rev, _)| *rev == object.rev);
        let (archive, says) = match archiving {
            None => ("Archive", None),
            Some((_, None)) => ("Archiving", None),
            Some((_, Some(problem))) => ("Archive", Some(problem.clone())),
        };
        let line = match says {
            Some(problem) => sizes.text(div(), 11., 16., ERROR).child(sizes.words(problem)),
            None => sizes
                .text(div(), 11., 16., MUTED)
                .child(sizes.words([by, when, sure].into_iter().flatten().collect::<Vec<_>>().join(" · "))),
        };
        let footer = div()
            .flex()
            .items_center()
            .gap(sizes.px(8.))
            .child(line.flex_1().min_w_0())
            .children(self.can_answer().then(|| card.button(archive, (false, archive == "Archive"), |viewer, id, window, cx| {
                viewer.archive_question(id, window, cx);
            })));
        (items, Some(footer))
    }

    /// Whether a press at `at` is the question `id`'s where `place` shows it, and not a tile's or a
    /// dialog's over it.
    fn over_question(&self, id: &str, place: Place, at: Point<Pixels>, window: &Window) -> bool {
        match place {
            Place::Panel => true,
            Place::Tile => self.content_hit(id, at, window),
        }
    }

    /// Whether the press that goes on has moved what it took hold of, or selected text.
    fn moving_tile(&self) -> bool {
        self.selects_words() || match &self.drag {
            Some(super::Drag::Object(gesture)) => gesture.preview().is_some(),
            Some(super::Drag::Click(..) | super::Drag::Control(..)) | None => false,
            Some(_) => true,
        }
    }

    /// The user turns to the question `id` where `place` shows it: the keyboard leaves whatever else
    /// had it.
    fn enter_question(&mut self, id: &str, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_browser_address(window, cx);
        if place == Place::Tile && (self.selection.single() != Some(id) || !self.answering.composing(id)) {
            self.leave_tile(window, cx);
            self.selection.select(id);
            self.edits.stroke_notice = None;
            self.acknowledge_selection(false, cx);
        }
        self.keyboard.focus(window, cx);
        self.answering.place = place;
    }

    /// A key on a selected tile whose question is open: a digit picks an option, Tab types the
    /// note, and Enter starts an answer as `A` does in the drawer. Returns whether that is all the
    /// key does: a digit goes on to the answer, now that it has the keys.
    pub(super) fn take_up_tile(&mut self, key: &gpui::Keystroke) -> bool {
        if self.drawer || key.modifiers.modified() || self.tool != super::Tool::Select || self.camera.zoom() < BODY_ZOOM
            || !matches!(self.answering.keys(), Keys::Browse) || !self.can_answer()
        {
            return false;
        }
        let Some(ask) = self.selection.single().and_then(|id| Self::open_ask(&self.scene, id)) else { return false };
        if self.answering.draft(&ask.id).is_some_and(Draft::busy) {
            return false;
        }
        let all = match key.key.as_str() {
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" if !ask.options.is_empty() => {
                self.answering.turn_to(ask);
                false
            }
            // On one that Tab came to, it goes on.
            "tab" if self.tabbed.as_ref() != Some(&ask.id) => {
                self.tabbed = Some(ask.id.clone());
                self.answering.click_note(ask);
                true
            }
            "enter" => {
                self.answering.begin(ask);
                true
            }
            _ => return false,
        };
        self.answering.place = Place::Tile;
        self.reveal_on_tile(self.selection.single().unwrap_or_default());
        all
    }

    pub(super) fn set_confidence(&mut self, id: &str, sure: Option<f64>) {
        if self.can_answer() && let Some(ask) = Self::open_ask(&self.scene, id) {
            self.answering.set_confidence(ask, sure);
            self.yield_to_ask();
        }
    }

    fn open_context(&mut self, id: &str, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = Self::open_ask(&self.scene, id).and_then(|ask| ask.context.get(index)).cloned() else { return };
        match item {
            AskContext::Object(id) => {
                if let Some(frame) = self.context_frame(&id) {
                    self.show_link_target(&id, frame, window);
                    self.acknowledge_selection(false, cx);
                }
            }
            AskContext::Url(url) if web(&url) => self.open_link(&url, id, window.modifiers().alt, window, cx),
            AskContext::Url(_) => {}
            AskContext::Path(path, None) if media_link(&path) => self.open_media(&path, Some(id), window, cx),
            AskContext::Path(path, lines) => {
                self.open_code_beside(id, &path, lines.map_or(1, |(first, _)| first), window, cx);
            }
        }
    }

    /// The Dismiss button: takes the question back, as its asker can.
    pub(super) fn dismiss(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ask) = Self::open_ask(&self.scene, id).cloned() else { return };
        if self.answering.draft(id).is_some_and(Draft::busy) {
            return;
        }
        let closing = Closing { ask: ask.id.clone(), rev: ask.rev, epoch: self.answering.view().1, archive: false };
        let board = self.board_tabs.active_key().cloned();
        let task = self.close_question(closing, window, cx, move |viewer, id, outcome| {
            viewer.settle_board_answer(board.as_ref(), id, outcome);
        });
        self.answering.dismissing(&ask, task);
    }

    fn archive_question(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = &self.scene else { return };
        let Some(rev) = scene.object(id).filter(|object| !object.archived()).map(|object| object.rev) else { return };
        let closing = Closing { ask: id.to_owned(), rev, epoch: scene.epoch, archive: true };
        self.questions.archiving.retain(|id, _| scene.object(id).is_some_and(|object| !object.archived()));
        self.questions.archiving.insert(id.to_owned(), (rev, None));
        self.close_question(closing, window, cx, move |viewer, id, outcome| {
            if let Some(archiving) = viewer.questions.archiving.get_mut(id).filter(|(at, _)| *at == rev) {
                archiving.1 = outcome.err();
            }
        })
        .detach();
    }

    fn close_question(
        &mut self, closing: Closing, window: &mut Window, cx: &mut Context<Self>,
        settle: impl FnOnce(&mut Self, &str, Result<(), String>) + 'static,
    ) -> Task<()> {
        let answers = self.answers.clone();
        let view = self.answering.view();
        let step = self.edits.question_step();
        cx.spawn_in(window, async move |this, cx| {
            let id = closing.ask.clone();
            let result = match answers {
                Some(answers) => answers.close(closing, step.clone()).await,
                None => Err(easl_desktop::TransportError::Unsent),
            };
            let _ = this.update_in(cx, |viewer, _, cx| {
                if result.is_ok() {
                    viewer.edits.question_landed(&step);
                }
                let outcome = result.map(drop).map_err(|error| {
                    eprintln!("closing {id} failed: {error}");
                    viewer.failure(&error, view)
                });
                settle(viewer, &id, outcome);
                cx.notify();
            });
        })
    }

    /// Keeps what an answer composed on a tile has just changed in view there.
    pub(super) fn reveal_on_tile(&self, id: &str) {
        let scrolls = self.questions.scrolls.borrow();
        let Some(scroll) = scrolls.get(id).filter(|_| self.answering.place == Place::Tile) else { return };
        if self.answering.typing(id) {
            scroll.handle.scroll_to_bottom();
        } else if let Some(picked) = Self::open_ask(&self.scene, id)
            .and_then(|ask| self.answering.draft(id)?.picked(ask))
        {
            scroll.handle.scroll_to_item(scroll.options + picked);
        }
    }

    /// Once a frame has drawn its questions: draws again once a time that it shows reads
    /// otherwise.
    pub(super) fn follow_question_times(&mut self, cx: &mut Context<Self>) {
        let Some(at) = self.questions.changes.take() else {
            self.questions.tick = None;
            return;
        };
        if self.questions.tick.as_ref().is_some_and(|(next, _)| *next <= at && *next > Instant::now()) {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(at.saturating_duration_since(Instant::now())).await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.questions.tick = None;
                cx.notify();
            });
        });
        self.questions.tick = Some((at, task));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scene(objects: serde_json::Value) -> Scene {
        let snapshot = json!({"board": "brd_fixture", "root": "/fixture", "revision": 1, "objects": objects});
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    #[test]
    fn context_chips_distinguish_titles_untitled_tiles_and_gone_tiles() {
        let note = |id, width, title| {
            json!({
                "id": id, "type": "note", "z": 1, "rev": 1,
                "frame": {"x": 0, "y": 0, "w": width, "h": 100}, "props": {"title": title},
            })
        };
        let scene = scene(json!([
            note("obj_titled", 100, "Release notes"), note("obj_empty", 100, ""), note("obj_hidden", 0, "Hidden notes"),
            {
                "id": "obj_ask", "type": "question", "z": 2, "rev": 1, "frame": {"x": 0, "y": 200, "w": 100, "h": 100},
                "props": {"context": [
                    {"object": "obj_titled"}, {"object": "obj_empty"}, {"object": "obj_hidden"}, {"object": "obj_missing"},
                    {"path": "README.md"}, {"path": "src/a.rs", "lines": {"start": 8, "end": 12}},
                    {"path": "src/b.rs", "lines": {"start": 2, "end": 2}},
                    {"url": "https://example.com/plan/"}, {"url": "file:///etc/passwd"},
                ]},
            },
        ]));
        let chips: Vec<_> = scene.asks[0].context.iter().map(|item| context_chip(&scene, item)).collect();
        assert_eq!(chips, [
            ("Release notes".into(), true),
            ("obj_empty".into(), true),
            ("Hidden notes".into(), false),
            ("obj_missing (gone)".into(), false),
            ("README.md".into(), true),
            ("src/a.rs:8-12".into(), true),
            ("src/b.rs:2".into(), true),
            ("example.com/plan".into(), true),
            ("/etc/passwd".into(), false),
        ]);
    }

    #[test]
    fn in_a_small_tile_the_question_makes_room_for_its_options() {
        let options = |why: &str| ["Yes", "No"].map(|label| json!({"id": label, "label": label, "why": why}));
        let scene = scene(json!([{
            "id": "obj_ask", "type": "question", "z": 1, "rev": 1, "frame": {"x": 0, "y": 0, "w": 300, "h": 190},
            "props": {"question": "Delete the old one?", "options": options("Less to keep")},
        }]));
        let fit = |room| Fit::new(&scene.asks[0], room, FOOTER);
        assert!(!fit(260.).tight && fit(260.).rows >= 3, "it has room for the reasons");
        assert!(fit(160.).tight && fit(160.).rows >= 1, "one line of the question, and both options");
        assert_eq!((fit(110.).tight, fit(110.).rows), (true, 0), "the title bar has the question");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_note_stays_in_view_while_it_is_typed_and_its_question_zooms() {
        use super::super::tests::{press_viewer_key, with_keyboard_board};

        with_keyboard_board(json!([{
            "id": "obj_ask", "type": "question", "rev": 1, "z": 0,
            "frame": {"x": 20, "y": 80, "w": 420, "h": 300},
            "props": {"question": "Ship the new checkout to everyone, or to 10% first?", "options": [
                {"id": "some", "label": "10% first", "why": "Rolls back in a minute"},
                {"id": "all", "label": "Everyone", "why": "No second deploy"},
            ]},
        }]), |cx, handle| {
            let window: gpui::AnyWindowHandle = handle.into();
            // How far the tile is scrolled once it is drawn at `level`, and how far it can be.
            let drawn = |cx: &mut gpui::App, level: f64| {
                handle.update(cx, |viewer, _, _| {
                    viewer.scene.as_mut().unwrap().objects[0].show_level(Some(level));
                }).unwrap();
                window.update(cx, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
                handle.update(cx, |viewer, _, _| {
                    let scroll = &viewer.questions.scrolls.borrow()["obj_ask"].handle;
                    (-scroll.offset().y, scroll.max_offset().y)
                }).unwrap()
            };
            drawn(cx, 1.);
            handle.update(cx, |viewer, window, cx| {
                let (answers, _requests) = easl_desktop::answer_channel();
                viewer.answers = Some(answers);
                viewer.selection.select("obj_ask");
                press_viewer_key(viewer, window, cx, "tab");
                assert!(viewer.answering.typing_at("obj_ask", Place::Tile));
            }).unwrap();
            for level in [1., 1.5, 2.2, 1.7] {
                let (at, end) = drawn(cx, level);
                assert!(at == end && (end > px(0.) || level == 1.), "{level}: {at:?} of {end:?}");
            }

            // Whoever scrolled up to read the question again stays there.
            handle.update(cx, |viewer, _, _| {
                viewer.questions.scrolls.borrow()["obj_ask"].handle.set_offset(point(px(0.), px(0.)));
            }).unwrap();
            assert_eq!([1.7, 2.].map(|level| drawn(cx, level).0), [px(0.); 2]);
        });
    }

    #[test]
    fn a_countdown_shows_under_an_hour_and_wakes_the_window_only_when_it_reads_otherwise() {
        assert_eq!(left(7200, 0), (None, Some(3601)));
        assert_eq!(left(3600, 0), (None, Some(1)));
        // Each wake lands where the text has just changed, and not before.
        let mut now = 0;
        let mut read = Vec::new();
        while let (text, Some(next)) = left(3 * 60 + 2, now) {
            assert_eq!(left(3 * 60 + 2, now + next - 1).0, text, "at {now}");
            now += next;
            read.push(text.unwrap());
        }
        assert_eq!(&read[..5], ["3m left", "2m left", "1m left", "59s left", "58s left"]);
        assert_eq!(left(0, now), (Some("0s left".into()), None), "it waits for the host without a wake");
        for (past, text, next) in [
            (-5, "now", 60), (59, "now", 1), (60, "1m ago", 60), (3599, "59m ago", 1),
            (7300, "2h ago", 3500), (3 * 86_400, "3d ago", 86_400),
        ] {
            assert_eq!(ago(100, 100 + past), (text.into(), next), "{past}");
        }
    }

    #[test]
    fn a_closed_question_says_how_it_ended_from_the_hosts_props() {
        let question = |id: &str, props: serde_json::Value| {
            let mut all = json!({
                "question": "Ship it?", "keep": true,
                "options": [{"id": "now", "label": "Now"}, {"id": "later", "label": "Later"}],
            });
            all.as_object_mut().unwrap().extend(props.as_object().unwrap().clone());
            json!({
                "id": id, "type": "question", "z": 1, "rev": 2, "updatedAt": 819_880_171.5,
                "frame": {"x": 0, "y": 0, "w": 460, "h": 148}, "props": all,
            })
        };
        let answer = |correct: bool| json!({
            "option": "now", "at": "2026-12-25T08:29:31Z", "by": {"kind": "agent", "tile": "obj_term"},
            "confidence": 0.85, "correct": correct,
        });
        let scene = scene(json!([
            question("obj_plain", json!({"status": "answered", "answer": {"note": "go", "at": "bad", "confidence": 7}})),
            question("obj_right", json!({"status": "answered", "correct": "now", "answer": answer(true)})),
            question("obj_wrong", json!({"status": "answered", "correct": "later", "answer": answer(false)})),
            question("obj_back", json!({"status": "cancelled", "answer": answer(true)})),
            question("obj_late", json!({"status": "expired", "expiresAt": "2026-12-25T08:00:00Z"})),
        ]));
        let outcome = |id: &str| scene.asked(scene.object(id).unwrap()).unwrap().outcome.unwrap();
        let right = outcome("obj_right");
        assert_eq!((right.confidence, right.by.as_deref(), right.at), (Some(85), Some("obj_term"), Some(1_798_187_371)));
        // A confidence that is no share, and a time that is none, are left out: the host's own
        // stamp says when.
        let plain = outcome("obj_plain");
        assert_eq!((plain.confidence, plain.note.as_deref(), plain.at), (None, Some("go"), Some(1_798_187_371)));
        assert_eq!((outcome("obj_back").option.as_deref(), outcome("obj_back").at), (None, Some(1_798_187_371)));
        assert_eq!(outcome("obj_late").at, Some(1_798_185_600));
    }
}
