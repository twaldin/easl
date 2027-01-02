//! The Settings window: what `settings.json` holds, a row for each setting, over the board.
use super::icons::{self, Icon};
use super::style::{choice, control, icon_button, well};
use super::{ChromeTextSize, Viewer, app_menu::scroll_cue, modal};
use crate::palette::{
    self, ACCENT, ANSI, BOARD, Colors, FLOATING, FOCUS_RING, HAIRLINE, HEADER, HIGHLIGHT, INK, MUTED, PANEL, RAISED, TILE, index, rgb,
};
use crate::settings::{self, Accent, Change, Cursor, Footer, KeyRepeat, PromptBar, Settings, Side};
use crate::themes::{DARKS, LIGHTS, Oklch, ROUNDEST, Seeds, TINT, VIVID, gray, lightness};
use gpui::{
    Bounds, Canvas, Context, Corners, Div, FontWeight, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    ScrollHandle, ScrollStrategy, SharedString, Stateful, UniformListScrollHandle, Window, canvas, div, linear_color_stop, linear_gradient, point, prelude::*,
    px, quad, size, transparent_black, uniform_list,
};
use easl_desktop::mods::{Ask as ModAsk, Generation, Permission};
use serde_json::{Value, json};
use std::{cell::RefCell, ops::Range, rc::Rc, sync::Arc};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Theme,
    Text,
    Terminal,
    Board,
    Shortcuts,
    Mods,
}

impl Tab {
    const ALL: [Self; 6] = [Self::Theme, Self::Text, Self::Terminal, Self::Board, Self::Shortcuts, Self::Mods];

    const fn label(self) -> &'static str {
        match self {
            Self::Theme => "Theme",
            Self::Text => "Text",
            Self::Terminal => "Terminal",
            Self::Board => "Board",
            Self::Shortcuts => "Shortcuts",
            Self::Mods => "Mods",
        }
    }

    const fn icon(self) -> Icon {
        match self {
            Self::Theme => icons::PALETTE,
            Self::Text => icons::TEXT,
            Self::Terminal => icons::TERMINAL,
            Self::Board => icons::DIAGRAM,
            Self::Shortcuts => icons::KEYS,
            Self::Mods => icons::DIAGRAM,
        }
    }

    fn rows(self) -> &'static [Row] {
        match self {
            Self::Theme if settings::get().theme() == settings::CUSTOM => &[
                Row::Theme,
                Row::Color(Seed::Background), Row::Axis(Seed::Background, Axis::Hue), Row::Axis(Seed::Background, Axis::Chroma),
                Row::Axis(Seed::Background, Axis::Light), Row::Contrast,
                Row::Color(Seed::Accent), Row::Axis(Seed::Accent, Axis::Hue), Row::Axis(Seed::Accent, Axis::Chroma),
                Row::Axis(Seed::Accent, Axis::Light), Row::Corners,
            ],
            Self::Theme => &[Row::Theme, Row::Accent],
            Self::Text => &[Row::UiFont, Row::CodeFont, Row::TextSize],
            Self::Terminal => &[Row::TerminalFont, Row::TerminalSize, Row::Cursor, Row::CopyOnSelect, Row::ClipboardWrite],
            Self::Board => &[Row::ExpandedZoom, Row::Diagonal, Row::Lasso, Row::PanelSide, Row::PromptBar, Row::TileBar, Row::TileKeys, Row::Footer, Row::Updates, #[cfg(unix)] Row::KeepServing],
            Self::Shortcuts | Self::Mods => &[],
        }
    }
}

/// A color that a custom theme is made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seed {
    Background,
    Accent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    Hue,
    Chroma,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Theme,
    Accent,
    /// One of a custom theme's colors as `#rrggbb`, and what slides it.
    Color(Seed),
    Axis(Seed, Axis),
    Contrast,
    Corners,
    UiFont,
    CodeFont,
    TextSize,
    TerminalFont,
    TerminalSize,
    Cursor,
    CopyOnSelect,
    ClipboardWrite,
    PanelSide,
    PromptBar,
    TileBar,
    TileKeys,
    Footer,
    ExpandedZoom,
    Diagonal,
    Lasso,
    Updates,
    #[cfg_attr(windows, allow(dead_code))]
    KeepServing,
}

impl Row {
    const fn label(self) -> &'static str {
        match self {
            Self::Theme => "Theme",
            Self::Accent | Self::Color(Seed::Accent) => "Accent",
            Self::Color(Seed::Background) => "Background",
            Self::Axis(_, Axis::Hue) => "Hue",
            Self::Axis(_, Axis::Chroma) => "Color",
            Self::Axis(_, Axis::Light) => "Light",
            Self::Contrast => "Contrast",
            Self::Corners => "Corners",
            Self::UiFont => "Interface font",
            Self::CodeFont => "Code font",
            Self::TextSize => "Text size",
            Self::TerminalFont => "Font",
            Self::TerminalSize => "Size",
            Self::Cursor => "Cursor",
            Self::CopyOnSelect => "Copy on select",
            Self::ClipboardWrite => "Programs can copy",
            Self::PanelSide => "Work panel",
            Self::PromptBar => "Prompt",
            Self::TileBar => "Tile bar",
            Self::TileKeys => "Held tile keys",
            Self::Footer => "Bottom bar",
            Self::ExpandedZoom => "Zoom past 100%",
            Self::Diagonal => "Diagonal scrolling",
            Self::Lasso => "Lasso selection",
            Self::Updates => "Update automatically",
            Self::KeepServing => "Serve after quit",
        }
    }

    /// Where a font row's choice goes in the settings file.
    const fn font(self) -> Option<&'static [&'static str]> {
        match self {
            Self::UiFont => Some(&["uiFont"]),
            Self::CodeFont => Some(&["monoFont"]),
            Self::TerminalFont => Some(&["terminal", "font"]),
            _ => None,
        }
    }

    const fn slides(self) -> bool {
        matches!(self, Self::Axis(..) | Self::Contrast | Self::Corners)
    }

    const fn toggle(self) -> bool {
        matches!(self, Self::CopyOnSelect | Self::ClipboardWrite | Self::ExpandedZoom | Self::Diagonal | Self::Lasso | Self::Updates | Self::TileBar | Self::KeepServing)
    }
}

/// The installed fonts, to choose one for `row`.
struct Fonts {
    row: Row,
    names: Rc<Vec<SharedString>>,
    /// The first row is the app's own font; `names[cursor - 1]` the others.
    cursor: usize,
    scroll: UniformListScrollHandle,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsFocus {
    Row(Row),
    ResetDesktop,
}

impl SettingsFocus {
    fn index(self, rows: &[Row], reset: bool) -> Option<usize> {
        match self {
            Self::Row(row) => rows.iter().position(|&shown| shown == row),
            Self::ResetDesktop => reset.then_some(rows.len()),
        }
    }
}

#[derive(Default)]
pub(super) struct SettingsWindow {
    tab: Tab,
    cursor: Option<SettingsFocus>,
    /// The keys chose last, so that the row they are on shows.
    keys: bool,
    fonts: Option<Fonts>,
    /// Each [`Seed`] as it was slid to last: gray and black have no hue, and would lose the one they had.
    held: [Option<Oklch>; 2],
    /// What is dragged, and what the file gets once it is let go.
    drag: Option<(Row, Vec<Change>)>,
    /// The digits typed so far for a color.
    typed: Option<(Seed, String)>,
    error: Option<SharedString>,
    mod_buttons: RefCell<ModButtons>,
    scroll: ScrollHandle,
}

#[derive(Default)]
pub(super) enum DesktopReset {
    #[default]
    Idle,
    Pending,
    Finished(Result<(), SharedString>),
}

impl DesktopReset {
    fn receipt(appearance: Option<&str>, shortcuts: Option<&str>, mods: Option<&str>) -> Self {
        let mut errors = String::new();
        for (part, error) in [("appearance", appearance), ("shortcuts", shortcuts), ("mods", mods)] {
            if let Some(error) = error {
                if !errors.is_empty() { errors.push(' '); }
                use std::fmt::Write;
                let _ = write!(&mut errors, "Could not reset {part}: {error}");
            }
        }
        Self::Finished(if errors.is_empty() { Ok(()) } else { Err(errors.into()) })
    }

    fn message(&self) -> Option<(SharedString, u32)> {
        match self {
            Self::Idle => None,
            Self::Pending => Some(("Resetting…".into(), MUTED)),
            Self::Finished(Ok(())) => Some(("Defaults restored. Mods turned off.".into(), MUTED)),
            Self::Finished(Err(error)) => Some((error.clone(), crate::palette::ERROR)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModLocation {
    Row(usize),
    Footer,
}

#[derive(Default)]
struct ModButtons {
    buttons: Vec<ModButton>,
    focus: Option<ModFocus>,
}

struct ModFocus {
    action: ModButton,
    /// Until a render highlights this choice, there is nothing to activate.
    location: Option<ModLocation>,
}

impl ModButtons {
    fn begin_render(&mut self) -> Option<ModFocus> {
        self.buttons.clear();
        self.focus.take()
    }

    fn draw(&mut self, action: &ModButton, location: ModLocation, previous: &mut Option<ModFocus>, scroll: &ScrollHandle) -> bool {
        self.buttons.push(action.clone());
        let Some(mut focus) = previous.take_if(|focus| &focus.action == action) else { return false };
        if focus.location != Some(location) && let ModLocation::Row(row) = location {
            scroll.scroll_to_item(row);
        }
        focus.location = Some(location);
        self.focus = Some(focus);
        true
    }

    fn choose(&mut self, down: bool) {
        let index = self.focus.as_ref().and_then(|focus| self.buttons.iter().position(|button| button == &focus.action))
            .map_or(0, |index| if down { (index + 1).min(self.buttons.len() - 1) } else { index.saturating_sub(1) });
        self.focus = self.buttons.get(index).map(|action| ModFocus { action: action.clone(), location: None });
    }

    fn activate(&mut self, scroll: &ScrollHandle) -> Option<ModButton> {
        if let ModLocation::Row(row) = self.focus.as_ref()?.location? {
            let row = scroll.bounds_for_item(row)?;
            let view = scroll.bounds();
            let offset = scroll.offset().y;
            // A mouse scroll can move the ring off screen after it was drawn.
            if row.top() + offset < view.top() - px(1.) || row.bottom() + offset > view.bottom() + px(1.) {
                return None;
            }
        }
        self.focus.take().map(|focus| focus.action)
    }
}

#[derive(Clone, PartialEq, Eq)]
enum ModButton {
    Allow { name: Arc<str>, generation: Generation, permissions: Vec<Permission> },
    Turn { name: Arc<str>, on: bool },
    Revoke(Arc<str>),
    ResetDesktop,
}

impl ModButton {
    const RESET_LABEL: &str = "Reset desktop configuration";
    fn label(&self) -> &'static str {
        match self {
            Self::Allow { .. } => "Allow",
            Self::Turn { on: true, .. } => "Turn on",
            Self::Turn { on: false, .. } => "Turn off",
            Self::Revoke(_) => "Revoke access",
            Self::ResetDesktop => Self::RESET_LABEL,
        }
    }

    fn run(self, viewer: &mut Viewer, cx: &mut Context<Viewer>) {
        let ask = match self {
            Self::Allow { name, generation, permissions } => ModAsk::Allow { name, generation, permissions },
            Self::Turn { name, on } => ModAsk::Turn { name, on },
            Self::Revoke(name) => ModAsk::Revoke { name },
            Self::ResetDesktop => return viewer.reset_desktop_configuration(cx),
        };
        viewer.ask_mods(ask, cx);
    }
}

fn at<T: PartialEq>(all: &[T], one: &T) -> usize {
    all.iter().position(|other| other == one).unwrap_or(0)
}

const CURSORS: [(Cursor, &str); 3] = [(Cursor::Block, "Block"), (Cursor::Bar, "Bar"), (Cursor::Underline, "Underline")];
const SIDES: [(Side, &str); 2] = [(Side::Left, "Left"), (Side::Right, "Right")];
const FOOTERS: [(Footer, &str); 2] = [(Footer::Slim, "Slim"), (Footer::Full, "Full")];
const BARS: [(PromptBar, &str); 2] = [(PromptBar::Auto, "When used"), (PromptBar::Always, "Always")];
const REPEATS: [(KeyRepeat, &str); 4] =
    [(KeyRepeat::Off, "One step"), (KeyRepeat::Slow, "Slow"), (KeyRepeat::Medium, "Medium"), (KeyRepeat::Fast, "Fast")];

/// The dialog of every page of Settings, Keyboard Shortcuts among them: the pages by name at the left,
/// and `body`, that of `current`. A press outside it calls `dismiss`, and its button `close`.
pub(super) fn dialog(
    current: Tab, body: Div, chrome: ChromeTextSize, cx: &Context<Viewer>, dismiss: fn(&mut Viewer), close: fn(&mut Viewer),
) -> Div {
    let entry = |id: usize| {
        div().id(("settings-page", id)).px_2().h(chrome.px(30.)).flex().flex_none().items_center().gap_2().rounded(control()).cursor_pointer()
            .text_size(chrome.px(13.)).text_color(rgb(MUTED)).hover(|entry| entry.bg(rgb(HIGHLIGHT)).text_color(rgb(INK)))
    };
    let pages = div().flex().flex_col().flex_none().w(chrome.px(136.)).gap(px(2.))
        .children(Tab::ALL.into_iter().enumerate().map(|(at, tab)| {
            let on = tab == current;
            entry(at).when(on, |entry| entry.bg(rgb(HIGHLIGHT)).text_color(rgb(INK)))
                .child(tab.icon().draw(chrome.px(16.), if on { INK } else { MUTED }))
                .child(tab.label())
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    viewer.show_settings_tab(tab);
                    cx.notify();
                }))
        }))
        .child(div().flex_1())
        .child(entry(Tab::ALL.len()).child(icons::EXTERNAL.draw(chrome.px(16.), MUTED)).child("settings.json").on_mouse_down(MouseButton::Left, cx.listener(|viewer, _: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            viewer.open_settings_file(cx);
        })));
    let heading = div().flex().flex_none().items_center().justify_between()
        .child(div().px_2().text_size(chrome.px(15.)).font_weight(FontWeight::SEMIBOLD).child(current.label()))
        .child(icon_button("settings-close", icons::CLOSE, false, 28., chrome).on_mouse_down(MouseButton::Left, cx.listener(
            move |viewer, _: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                close(viewer);
                viewer.overlay_click = true;
                cx.notify();
            },
        )));
    let panel = div().max_w(chrome.px(720.)).child(
        div().flex().h(chrome.px(480.)).min_h_0().flex_shrink(1.).child(pages)
            .child(div().flex_none().w(px(1.)).mx_3().my(px(-12.)).bg(rgb(HAIRLINE)))
            .child(div().flex_1().min_w_0().px_1().flex().flex_col().gap_2().child(heading).child(body.flex_1().min_h_0())),
    );
    modal(panel, 72., cx, dismiss)
}

/// A board in `colors`, small: a selected tile, a terminal, and the footer.
fn miniature(colors: &Colors, corners: f32) -> Div {
    let color = |slot| rgb(colors[index(slot)]);
    let line = |width: f32, slot| div().h(px(2.)).w(px(width)).bg(color(slot));
    let round = corners * 0.4;
    let tile = |edge| {
        div().absolute().rounded(px(round)).border_1().border_color(color(edge)).bg(color(TILE)).flex().flex_col()
            .child(div().h(px(8.)).rounded_t(px((round - 1.).max(0.))).bg(color(HEADER)))
    };
    let body = || div().p(px(4.)).flex().flex_col().gap(px(3.));
    div().relative().w_full().h(px(76.)).rounded(px(corners * 0.5)).bg(color(BOARD))
        .child(tile(ACCENT).left(px(9.)).top(px(9.)).w(px(56.)).h(px(44.))
            .child(body().child(line(34., INK)).child(line(42., MUTED)).child(line(26., MUTED)).child(line(14., ACCENT))))
        .child(tile(HAIRLINE).right(px(9.)).top(px(18.)).w(px(42.)).h(px(40.))
            .child(body().child(line(22., ANSI[2])).child(line(28., INK)).child(line(18., ANSI[3])).child(line(24., ANSI[4]))))
        .child(div().absolute().bottom_0().left_0().right_0().h(px(8.)).rounded_b(px(corners * 0.5)).bg(color(PANEL))
            .border_t_1().border_color(color(HAIRLINE)))
}

/// The themes there are, by name, and what each looks like. One made from what shows now is last.
fn themes(now: &Settings) -> Vec<(SharedString, Colors, f32)> {
    let made = |seeds: &Seeds| (SharedString::new_static(settings::CUSTOM), seeds.derive(), seeds.corners);
    let custom = match &now.custom {
        Some(custom) if now.theme() != settings::CUSTOM => made(custom),
        _ => (SharedString::new_static(settings::CUSTOM), now.look.colors, now.look.corners),
    };
    settings::THEMES.iter().map(|(name, colors)| (SharedString::new_static(name), **colors, palette::CORNER))
        .chain(now.themes.iter().filter_map(|named| {
            let (seeds, colors) = named.theme.as_ref().ok()?;
            Some((named.name.clone(), *colors, seeds.corners))
        }))
        .chain([custom]).collect()
}

/// The accents to choose from, the theme's own first, and which one is chosen.
fn accents(now: &Settings) -> (Vec<(Option<Accent>, u32)>, usize) {
    let own = themes(now).into_iter().find(|(name, ..)| name == now.theme()).map_or(now.look.colors, |(_, colors, _)| colors);
    let (light, own) = (palette::is_light(own[index(TILE)]), own[index(ACCENT)]);
    let others = Accent::ALL.into_iter().map(|accent| (Some(accent), accent.color(light))).filter(|&(_, color)| color != own);
    let all: Vec<_> = [(None, own)].into_iter().chain(others).collect();
    let chosen = all.iter().position(|(accent, _)| *accent == now.accent).unwrap_or(0);
    (all, chosen)
}

/// The lightnesses that slide an accent: those that read on the theme.
const fn accent_lightness(light: bool) -> [f32; 2] {
    if light { [0.2, 0.6] } else { [0.6, 1.] }
}

impl Seed {
    /// Where `color` is on `axis`, from 0 to 1, in a theme that is `light` or not.
    fn slid(self, color: Oklch, axis: Axis, light: bool) -> f32 {
        let part = |at: f32, [from, to]: [f32; 2]| ((at - from) / (to - from)).clamp(0., 1.);
        match (axis, self) {
            (Axis::Hue, _) => color.h,
            (Axis::Chroma, Self::Background) => part(color.c, [0., TINT]),
            (Axis::Chroma, Self::Accent) => part(color.c, [0., VIVID]),
            // Dark ones and light ones have half of the way each, as no text reads well on those between.
            (Axis::Light, Self::Background) if light => 0.5 + part(gray(color.l), [gray(LIGHTS), 1.]) / 2.,
            (Axis::Light, Self::Background) => part(gray(color.l), [0., gray(DARKS)]) / 2.,
            (Axis::Light, Self::Accent) => part(color.l, accent_lightness(light)),
        }
    }

    /// `color` with `axis` at `to`, the other way of [`Self::slid`].
    fn slide(self, color: Oklch, axis: Axis, to: f32, light: bool) -> Oklch {
        let along = |[from, end]: [f32; 2], to: f32| from + (end - from) * to;
        match (axis, self) {
            // A whole turn is no turn.
            (Axis::Hue, _) => Oklch { h: to.min(0.999), ..color },
            (Axis::Chroma, Self::Background) => Oklch { c: along([0., TINT], to), ..color },
            (Axis::Chroma, Self::Accent) => Oklch { c: along([0., VIVID], to), ..color },
            (Axis::Light, Self::Background) if to >= 0.5 => Oklch { l: lightness(along([gray(LIGHTS), 1.], to * 2. - 1.)), ..color },
            (Axis::Light, Self::Background) => Oklch { l: lightness(along([0., gray(DARKS)], to * 2.)), ..color },
            (Axis::Light, Self::Accent) => Oklch { l: along(accent_lightness(light), to), ..color },
        }
    }
}

/// A track that runs through `colors`, with a knob at `at` from 0 to 1. A press or a drag on it slides `row`.
fn slider(row: Row, colors: Vec<u32>, at: f32, dragged: bool, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Canvas<()> {
    let viewer = cx.entity().downgrade();
    canvas(|_, _, _| {}, move |bounds, (), window, _| {
        let (knob, tall, scale) = (bounds.size.height, px(6.), window.scale_factor());
        let track = Bounds::new(
            point(bounds.left() + knob / 2., bounds.center().y - tall / 2.), size((bounds.size.width - knob).max(px(1.)), tall),
        );
        let snap = |x: Pixels| px((f32::from(x) * scale).round() / scale);
        let (count, round) = (colors.len() - 1, tall / 2.);
        for (part, pair) in colors.windows(2).enumerate() {
            let [from, to] = [part, part + 1].map(|at| snap(track.left() + track.size.width * (at as f32 / count as f32)));
            let left = if part == 0 { round } else { px(0.) };
            let right = if part + 1 == count { round } else { px(0.) };
            window.paint_quad(quad(
                Bounds::from_corners(point(from, track.top()), point(to, track.bottom())),
                Corners { top_left: left, bottom_left: left, top_right: right, bottom_right: right },
                linear_gradient(90., linear_color_stop(rgb(pair[0]), 0.), linear_color_stop(rgb(pair[1]), 1.)),
                px(0.), transparent_black(), Default::default(),
            ));
        }
        let center = point(track.left() + track.size.width * at, track.center().y);
        let circle = |side: Pixels| Bounds::centered_at(center, size(side, side));
        window.paint_quad(quad(circle(knob), knob / 2., rgb(BOARD), px(0.), transparent_black(), Default::default()));
        window.paint_quad(quad(circle(knob - px(2.)), knob / 2., rgb(INK), px(0.), transparent_black(), Default::default()));

        let slide = move |viewer: &gpui::WeakEntity<Viewer>, x: Pixels, cx: &mut gpui::App| {
            let to = ((x - track.left()) / track.size.width).clamp(0., 1.);
            cx.stop_propagation();
            let _ = viewer.update(cx, |viewer, cx| viewer.drag_setting(row, to, cx));
        };
        if dragged {
            let moved = viewer.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase.capture() {
                    slide(&moved, event.position.x, cx);
                }
            });
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                if phase.capture() {
                    let _ = viewer.update(cx, |viewer, cx| viewer.drop_setting(cx));
                }
            });
        } else {
            window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                if phase.bubble() && event.button == MouseButton::Left && bounds.contains(&event.position) {
                    slide(&viewer, event.position.x, cx);
                }
            });
        }
    }).h(chrome.px(16.)).w_full()
}

fn segments(labels: impl IntoIterator<Item = (SharedString, bool)>, chrome: ChromeTextSize, pick: impl Fn(usize) -> Pick, cx: &Context<Viewer>) -> Div {
    well().children(labels.into_iter().enumerate().map(|(at, (label, on))| {
        choice(on, chrome).child(label).on_mouse_down(MouseButton::Left, choose(pick(at), cx))
    }))
}

fn switch(on: bool) -> Div {
    div().w(px(32.)).h(px(18.)).p(px(2.)).rounded_full().flex().cursor_pointer()
        .bg(rgb(if on { ACCENT } else { HIGHLIGHT })).when(on, |track| track.justify_end())
        .child(div().size(px(14.)).rounded_full().bg(rgb(if on { BOARD } else { MUTED })))
}

/// What a click or a key chooses: for `row`, its choice `at`.
#[derive(Clone, Copy)]
struct Pick {
    row: Row,
    at: usize,
}

fn choose(pick: Pick, cx: &Context<Viewer>) -> impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
    cx.listener(move |viewer, _: &MouseDownEvent, window, cx| {
        cx.stop_propagation();
        viewer.pick_setting(pick, window, cx);
    })
}

impl SettingsWindow {
    pub(super) fn at(tab: Tab) -> Self {
        Self { tab, ..Self::default() }
    }

    /// Whether something is held that the file does not have yet.
    pub(super) fn dragged(&self) -> bool {
        self.drag.is_some()
    }

    pub(super) fn failed(&mut self, error: String) {
        self.error = Some(error.into());
    }

    pub(super) fn render(&self, viewer: &Viewer, cx: &Context<Viewer>) -> Div {
        let chrome = viewer.chrome_text();
        let scroll = div().id("settings-body").size_full().pr_2().overflow_y_scroll().track_scroll(&self.scroll);
        let mut mod_focus = if self.tab == Tab::Mods { self.mod_buttons.borrow_mut().begin_render() } else { None };
        let body = match &self.fonts {
            Some(fonts) => scroll.child(self.font_list(fonts, chrome, cx)),
            None if self.tab == Tab::Theme => scroll.child(self.theme_page(viewer, chrome, cx)),
            None if self.tab == Tab::Mods => self.mod_page(scroll, viewer, chrome, &mut mod_focus, cx),
            None => scroll.child(div().flex().flex_col().children(self.tab.rows().iter().enumerate().map(|(at, &row)| {
                div().py(px(2.)).when(at > 0, |line| line.border_t_1().border_color(rgb(HAIRLINE)))
                    .child(div().flex().items_center().justify_between().gap_4().px_2().mx(px(-8.)).min_h(chrome.px(44.)).rounded(control())
                        .when(self.at_keys(SettingsFocus::Row(row)), |row| row.bg(rgb(RAISED)))
                        .child(div().flex_none().text_size(chrome.px(13.)).child(row.label()))
                        .child(viewer.setting(row, chrome, cx)))
            })).px_2()),
        };
        let reset = matches!(self.tab, Tab::Theme | Tab::Mods) && viewer.config_dir.is_some() && self.fonts.is_none();
        let body = div().flex().flex_col().gap_2()
            .child(div().relative().flex_1().min_h_0().child(body).child(scroll_cue(self.scroll.clone())))
            .children(settings::get().recovery.clone().map(|status| {
                div().flex_none().px_2().text_size(chrome.px(12.)).text_color(rgb(MUTED)).child(status)
            }))
            .children(reset.then(|| viewer.desktop_reset.message()).flatten().map(|(status, color)| {
                div().flex_none().px_2().text_size(chrome.px(12.)).text_color(rgb(color)).child(status)
            }))
            .children(self.error.clone().map(|error| {
                div().flex_none().px_2().text_size(chrome.px(12.)).text_color(rgb(crate::palette::ERROR)).child(error)
            }))
            .when(reset, |body| {
                let ready = viewer.shortcuts.can_restore();
                let focused = if self.tab == Tab::Mods {
                    self.mod_buttons.borrow_mut().draw(&ModButton::ResetDesktop, ModLocation::Footer, &mut mod_focus, &self.scroll)
                } else {
                    self.at_keys(SettingsFocus::ResetDesktop)
                };
                let button = super::connect::button(ModButton::RESET_LABEL, focused, false)
                    .id("reset-desktop-configuration").h(chrome.px(30.)).text_size(chrome.px(13.))
                    .when(!ready, |button| button.opacity(0.5))
                    .when(ready, |button| button.active(|button| button.opacity(0.7))
                        .on_mouse_down(MouseButton::Left, cx.listener(|viewer, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            viewer.reset_desktop_configuration(cx);
                        })));
                body.child(div().flex().flex_col().flex_none().items_start().gap_1().px_2().pt_2().border_t_1().border_color(rgb(HAIRLINE))
                    .child(button)
                    .child(div().text_size(chrome.px(12.)).text_color(rgb(MUTED))
                        .child("Restore appearance and shortcuts, and turn off mods. Draft files stay.")))
            });
        let close = |viewer: &mut Viewer| viewer.settings_window = None;
        dialog(self.tab, body, chrome, cx, close, close)
    }

    fn mod_page(
        &self, body: Stateful<Div>, viewer: &Viewer, chrome: ChromeTextSize, previous: &mut Option<ModFocus>, cx: &Context<Viewer>,
    ) -> Stateful<Div> {
        let mods = viewer.shown_mods(cx);
        let mut buttons = self.mod_buttons.borrow_mut();
        let mut body = body.flex().flex_col();
        if mods.is_empty() {
            return body.child(div().px_2().text_size(chrome.px(13.)).text_color(rgb(MUTED))
                .child("No mods. Add a .js file to the mods folder in your Easl configuration."));
        }
        let commands = super::shortcuts_config::Action::names();
        let mut button = |action: ModButton, row| {
            let index = buttons.buttons.len();
            let focused = buttons.draw(&action, ModLocation::Row(row), previous, &self.scroll);
            super::connect::button(action.label(), focused, false)
                .id(("mod-setting", index)).h(chrome.px(28.)).text_size(chrome.px(12.))
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    action.clone().run(viewer, cx);
                }))
        };
        for (index, one) in mods.iter().enumerate() {
            // Keep the controls separate from the potentially tall permission list for scroll_to_item.
            let row = 2 * index + 1;
            let allow = (!one.asks.is_empty()).then(|| button(ModButton::Allow {
                name: one.name.clone(), generation: one.generation, permissions: one.asks.clone(),
            }, row));
            let toggle = button(ModButton::Turn { name: one.name.clone(), on: !one.on }, row);
            let revoke = (!one.permissions.is_empty()).then(|| button(ModButton::Revoke(one.name.clone()), row));
            let details = div().flex().flex_col().flex_none().gap_1().px_2().pt_2().text_size(chrome.px(13.))
                .when(index > 0, |details| details.mt_2())
                .child(div().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(one.name.clone())))
                .children(one.error.as_ref().map(|error| div().text_color(rgb(crate::palette::ERROR)).child(SharedString::from(error.clone()))))
                .when(!one.permissions.is_empty(), |card| card
                    .child(div().text_color(rgb(MUTED)).child("Allowed"))
                    .children(one.permissions.iter().map(|permission| {
                        div().text_color(rgb(MUTED)).child(permission.says(&commands))
                    })))
                .when(!one.asks.is_empty(), |card| card
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Requested"))
                    .children(one.asks.iter().map(|permission| {
                        div().text_color(rgb(INK)).child(permission.says(&commands))
                    })));
            body = body.child(details)
                .child(div().flex().flex_none().flex_wrap().gap_2().mx_2().pt_1().pb_2().border_b_1()
                    .border_color(rgb(HAIRLINE)).children(allow).child(toggle).children(revoke));
        }
        body
    }

    fn at_keys(&self, focus: SettingsFocus) -> bool {
        self.keys && self.cursor == Some(focus)
    }

    fn theme_page(&self, viewer: &Viewer, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let now = settings::get();
        let cards = themes(&now).into_iter().enumerate().map(|(at, (name, colors, corners))| {
            let on = name == now.theme();
            let label = name.chars().next().into_iter().flat_map(char::to_uppercase).chain(name.chars().skip(1)).collect::<String>();
            div().id(("theme", at)).group("theme").flex().flex_col().gap(px(6.)).cursor_pointer()
                .child(div().p(px(2.)).rounded(px(corners * 0.5 + 4.)).border_2()
                    .border_color(rgb(if on { ACCENT } else { FLOATING }))
                    .group_hover("theme", |card| if on { card } else { card.border_color(rgb(HIGHLIGHT)) })
                    .child(miniature(&colors, corners)))
                .child(div().px_1().truncate().text_size(chrome.px(12.)).text_color(rgb(if on { INK } else { MUTED })).child(label))
                .on_mouse_down(MouseButton::Left, choose(Pick { row: Row::Theme, at }, cx))
        });
        let page = div().flex().flex_col().gap_4()
            .child(div().p(px(2.)).rounded(control()).when(self.at_keys(SettingsFocus::Row(Row::Theme)), |cards| cards.bg(rgb(RAISED)))
                .child(div().grid().grid_cols(4).gap_2().children(cards)));
        let rows = self.tab.rows();
        let row = |at: usize| {
            div().flex().items_center().gap_2().px_2().h(chrome.px(28.)).rounded(control()).text_size(chrome.px(12.))
                .when(self.at_keys(SettingsFocus::Row(rows[at])), |row| row.bg(rgb(RAISED)))
                .child(div().flex_none().min_w(chrome.px(60.)).child(rows[at].label()))
        };
        let Some(seeds) = now.look.seeds.as_ref().filter(|_| now.theme() == settings::CUSTOM) else {
            return page.child(row(1).child(viewer.setting(Row::Accent, chrome, cx)));
        };
        let halves = [1..6, 6..11].map(|half| {
            div().flex_1().min_w_0().flex().flex_col().children(half.map(|at| {
                let row = row(at);
                match rows[at] {
                    Row::Color(seed) => row.font_weight(FontWeight::MEDIUM).justify_between().child(self.color_field(seed, seeds, chrome, cx)),
                    slid => row.text_color(rgb(MUTED)).child(self.slider(slid, seeds, chrome, cx)),
                }
            }))
        });
        page.child(div().flex().gap_4().children(halves))
    }

    /// `seed` as it is, with the hue that it had if it is gray.
    fn seed(&self, seed: Seed, seeds: &Seeds) -> Oklch {
        let rgb = settings::hex(if seed == Seed::Background { &seeds.background } else { &seeds.accent }).unwrap_or(0);
        self.held[seed as usize].filter(|held| held.rgb() == rgb).unwrap_or_else(|| Oklch::of(rgb))
    }

    fn slider(&self, row: Row, seeds: &Seeds, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let light = seeds.light();
        let (at, colors, value) = match row {
            Row::Axis(seed, axis) => {
                let color = self.seed(seed, seeds);
                // A gray accent or background shows which hue it would get.
                let shown = if axis == Axis::Hue && seed == Seed::Accent { Oklch { l: 0.72, c: 0.17, ..color } }
                    else if axis == Axis::Hue { Oklch { l: 0.5, c: 0.08, ..color } } else { color };
                (seed.slid(color, axis, light), (0..=24).map(|step| seed.slide(shown, axis, step as f32 / 24., light).rgb()).collect(), None)
            }
            Row::Contrast => (seeds.contrast / 100., vec![HIGHLIGHT, INK], Some(seeds.contrast)),
            _ => (seeds.corners / ROUNDEST, vec![HIGHLIGHT, HIGHLIGHT], Some(seeds.corners)),
        };
        let dragged = self.drag.as_ref().is_some_and(|(dragged, _)| *dragged == row);
        div().flex_1().min_w_0().flex().items_center().gap_2()
            .child(div().flex_1().min_w_0().cursor_pointer().child(slider(row, colors, at, dragged, chrome, cx)))
            .children(value.map(|value| div().flex_none().w(chrome.px(24.)).text_right().text_color(rgb(INK)).child(format!("{value}"))))
    }

    /// The color of `seed` as `#rrggbb`, to type or paste another.
    fn color_field(&self, seed: Seed, seeds: &Seeds, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let shown = if seed == Seed::Background { &seeds.background } else { &seeds.accent };
        let typed = self.typed.as_ref().filter(|(typed, _)| *typed == seed).map(|(_, digits)| digits);
        div().flex().items_center().gap(px(6.)).h(chrome.px(24.)).px(px(6.)).rounded(control()).cursor_text()
            .border_1().border_color(rgb(if typed.is_some() { FOCUS_RING } else { HAIRLINE })).bg(rgb(PANEL))
            .child(div().flex_none().size(chrome.px(12.)).rounded_full().border_1().border_color(rgb(FOCUS_RING))
                .bg(rgb(settings::hex(shown).unwrap_or(0))))
            .child(div().w(chrome.px(60.)).font_family(settings::mono()).font_weight(FontWeight::NORMAL)
                .child(typed.map_or_else(|| shown.clone(), |digits| format!("#{digits}▏"))))
            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                viewer.type_color(seed);
                cx.notify();
            }))
    }

    fn font_list(&self, fonts: &Fonts, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let (names, cursor, row) = (fonts.names.clone(), fonts.cursor, fonts.row);
        let height = chrome.px(30.);
        let list = uniform_list("fonts", names.len() + 1, cx.processor(move |_, range: Range<usize>, _, cx| {
            range.map(|at| {
                let name = at.checked_sub(1).map(|at| names[at].clone());
                div().w_full().h(height).px_2().flex().items_center().rounded(control()).cursor_pointer()
                    .when(at == cursor, |one| one.bg(rgb(HIGHLIGHT)))
                    .hover(|one| one.bg(rgb(RAISED)))
                    .text_size(chrome.px(14.))
                    .map(|one| match &name {
                        Some(name) => one.font_family(name.clone()).child(name.clone()),
                        None => one.child("Default"),
                    })
                    .on_mouse_down(MouseButton::Left, choose(Pick { row, at }, cx))
            }).collect::<Vec<_>>()
        })).track_scroll(&fonts.scroll).h(chrome.px(420.));
        div().relative().child(list).child(scroll_cue(fonts.scroll.0.borrow().base_handle.clone()))
    }
}

impl Viewer {
    pub(super) fn show_settings_tab(&mut self, tab: Tab) {
        if tab == Tab::Shortcuts {
            self.settings_window = None;
            self.shortcuts.open();
        } else {
            self.shortcuts.close();
            self.settings_window = Some(SettingsWindow::at(tab));
        }
    }

    /// The choices of `row`, by name, and the current one.
    fn choices(&self, row: Row) -> (Vec<SharedString>, usize) {
        let now = settings::get();
        let named = |names: Vec<&'static str>, at| (names.into_iter().map(SharedString::new_static).collect(), at);
        match row {
            Row::Theme => {
                let names: Vec<SharedString> = themes(&now).into_iter().map(|(name, ..)| name).collect();
                let on = names.iter().position(|name| name == now.theme()).unwrap_or(0);
                (names, on)
            }
            Row::Accent => {
                let (all, chosen) = accents(&now);
                (vec![SharedString::default(); all.len()], chosen)
            }
            Row::TextSize => (
                ChromeTextSize::LEVELS.iter().map(|level| format!("{level}%").into()).collect(),
                self.chrome_text().0,
            ),
            Row::Cursor => named(CURSORS.map(|(_, name)| name).to_vec(), at(&CURSORS.map(|(one, _)| one), &now.terminal.cursor)),
            Row::PanelSide => named(SIDES.map(|(_, name)| name).to_vec(), at(&SIDES.map(|(one, _)| one), &now.work_panel.side)),
            Row::Footer => named(FOOTERS.map(|(_, name)| name).to_vec(), at(&FOOTERS.map(|(one, _)| one), &now.footer)),
            Row::PromptBar => named(BARS.map(|(_, name)| name).to_vec(), at(&BARS.map(|(one, _)| one), &now.prompt_bar)),
            Row::TileKeys => named(REPEATS.map(|(_, name)| name).to_vec(), at(&REPEATS.map(|(one, _)| one), &now.tile_key_repeat)),
            _ => {
                let on = match row {
                    Row::CopyOnSelect => now.terminal.copy_on_select,
                    Row::ClipboardWrite => now.terminal.clipboard_write,
                    Row::ExpandedZoom => self.expanded_zoom(),
                    Row::Diagonal => self.diagonal_scrolling(),
                    Row::Lasso => self.lasso_selection(),
                    Row::Updates => now.updates != Some(false),
                    Row::KeepServing => now.keep_serving,
                    Row::TileBar => now.tile_bar,
                    _ => false,
                };
                named(vec!["Off", "On"], usize::from(on))
            }
        }
    }

    fn setting(&self, row: Row, chrome: ChromeTextSize, cx: &Context<Self>) -> Div {
        if row.font().is_some() {
            let now = settings::get();
            let name = match row {
                Row::UiFont => settings::ui_font(),
                Row::TerminalFont => now.terminal.font.clone().unwrap_or_else(settings::mono),
                _ => settings::mono(),
            };
            let shown = if name.starts_with('.') { SharedString::new_static("Default") } else { name.clone() };
            return div().max_w(chrome.px(320.)).px_2().h(chrome.px(28.)).flex().items_center().rounded(control())
                .bg(rgb(RAISED)).hover(|one| one.bg(rgb(HIGHLIGHT))).cursor_pointer()
                .gap_1()
                .child(div().min_w_0().truncate().text_size(chrome.px(13.)).font_family(name).child(shown))
                .child(icons::DOWN.draw(chrome.px(16.), MUTED))
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    viewer.open_fonts(row, cx);
                }));
        }
        if row == Row::TerminalSize {
            let size = settings::get().terminal.font_size;
            let step = |icon, at| {
                icon_button(("terminal-size", at), icon, false, 24., chrome)
                    .on_mouse_down(MouseButton::Left, choose(Pick { row, at }, cx))
            };
            return well()
                .child(step(icons::MINUS, 0))
                .child(div().w(chrome.px(36.)).flex().justify_center().text_size(chrome.px(12.)).child(format!("{size}")))
                .child(step(icons::PLUS, 1));
        }
        let (labels, current) = self.choices(row);
        match row {
            Row::Accent => div().flex().gap_1().children(accents(&settings::get()).0.into_iter().enumerate().map(|(at, (_, color))| {
                div().size(px(26.)).flex().items_center().justify_center().rounded(px(13.)).border_2().cursor_pointer()
                    .border_color(rgb(if at == current { INK } else { FLOATING }))
                    .child(div().size(px(16.)).rounded(px(8.)).bg(rgb(color)))
                    .on_mouse_down(MouseButton::Left, choose(Pick { row, at }, cx))
            })),
            row if row.toggle() => switch(current == 1)
                .on_mouse_down(MouseButton::Left, choose(Pick { row, at: 1 - current }, cx)),
            _ => segments(labels.into_iter().enumerate().map(|(at, label)| (label, at == current)), chrome, |at| Pick { row, at }, cx),
        }
    }

    fn open_fonts(&mut self, row: Row, cx: &mut Context<Self>) {
        let Some(window) = &mut self.settings_window else { return };
        let mut names = cx.text_system().all_font_names();
        names.retain(|name| !name.starts_with('.'));
        let names: Vec<SharedString> = names.into_iter().map(Into::into).collect();
        let now = settings::get();
        let chosen = match row {
            Row::UiFont => now.ui_font.clone(),
            Row::CodeFont => now.mono_font.clone(),
            _ => now.terminal.font.clone(),
        };
        let cursor = chosen.and_then(|chosen| names.iter().position(|name| *name == chosen)).map_or(0, |at| at + 1);
        let scroll = UniformListScrollHandle::new();
        scroll.scroll_to_item(cursor, ScrollStrategy::Center);
        window.fonts = Some(Fonts { row, names: names.into(), cursor, scroll });
        cx.notify();
    }

    fn pick_setting(&mut self, Pick { row, at }: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let anchor = window;
        if let Some(window) = &mut self.settings_window {
            window.error = None;
            window.keys = false;
            window.typed = None;
            window.cursor = Some(SettingsFocus::Row(row));
        }
        if let Some(path) = row.font() {
            let fonts = self.settings_window.as_mut().and_then(|window| window.fonts.take());
            let name = fonts.and_then(|fonts| Some(json!(fonts.names.get(at.checked_sub(1)?)?.as_ref())));
            return self.set(path, name, cx);
        }
        match row {
            Row::Theme => {
                let now = settings::get();
                let Some((name, ..)) = themes(&now).into_iter().nth(at) else { return };
                let mut changes: Vec<Change> = vec![(&["theme"], Some(json!(name.as_ref())))];
                if name == settings::CUSTOM && now.custom.is_none() {
                    changes.push((&["custom"], Some(json!(now.look.seeds()))));
                }
                self.change_settings(changes, cx);
            }
            Row::Accent => {
                let accent = accents(&settings::get()).0.get(at).and_then(|(accent, _)| *accent);
                self.set(&["accent"], accent.map(|accent| json!(accent)), cx);
            }
            Row::Cursor => self.set(&["terminal", "cursor"], Some(json!(CURSORS[at].0)), cx),
            Row::PanelSide => self.set(&["workPanel", "side"], Some(json!(SIDES[at].0)), cx),
            Row::Footer => self.set(&["footer"], Some(json!(FOOTERS[at].0)), cx),
            Row::PromptBar => self.set(&["promptBar"], Some(json!(BARS[at].0)), cx),
            Row::TileKeys => self.set(&["tileKeyRepeat"], Some(json!(REPEATS[at].0)), cx),
            Row::TileBar => self.set(&["tileBar"], Some(json!(at == 1)), cx),
            Row::CopyOnSelect => self.set(&["terminal", "copyOnSelect"], Some(json!(at == 1)), cx),
            Row::ClipboardWrite => self.set(&["terminal", "clipboardWrite"], Some(json!(at == 1)), cx),
            Row::TerminalSize => {
                let size = settings::get().terminal.font_size;
                let size = if at == 0 { size.ceil() - 1. } else { size.floor() + 1. };
                self.set(&["terminal", "fontSize"], Some(json!(size.clamp(6., 48.))), cx);
            }
            Row::TextSize => self.set_chrome_text(ChromeTextSize(at)),
            Row::ExpandedZoom => self.change_zoom_limit(anchor, cx),
            Row::Diagonal => self.toggle_diagonal_scrolling(cx),
            Row::Lasso => self.toggle_lasso_selection(cx),
            Row::Updates => self.set(&["updates"], Some(json!(at == 1)), cx),
            Row::KeepServing => self.set(&["keepServing"], Some(json!(at == 1)), cx),
            Row::UiFont | Row::CodeFont | Row::TerminalFont | Row::Color(_) | Row::Axis(..) | Row::Contrast | Row::Corners => {}
        }
        cx.notify();
    }

    /// What makes `seed` of the custom theme `color`.
    fn color_changes(&mut self, seed: Seed, color: u32) -> Vec<Change> {
        let mut custom = settings::get().custom.clone().unwrap_or_default();
        let hex = palette::css(color);
        match seed {
            Seed::Background => custom.background = hex,
            Seed::Accent => custom.accent = hex,
        }
        let mut changes: Vec<Change> = vec![(&["custom"], Some(json!(custom)))];
        if seed == Seed::Accent {
            // It would go before the custom theme's own.
            changes.push((&["accent"], None));
        }
        changes
    }

    /// What slides `row` to `to`, from 0 to 1.
    fn slide_changes(&mut self, row: Row, to: f32) -> Vec<Change> {
        let now = settings::get();
        let (Some(window), Some(seeds)) = (&mut self.settings_window, &now.look.seeds) else { return Vec::new() };
        if let Row::Axis(seed, axis) = row {
            let color = seed.slide(window.seed(seed, seeds), axis, to, seeds.light());
            window.held[seed as usize] = Some(color);
            return self.color_changes(seed, color.rgb());
        }
        let mut custom = now.custom.clone().unwrap_or_default();
        match row {
            Row::Contrast => custom.contrast = (to * 100.).round(),
            _ => custom.corners = (to * ROUNDEST).round(),
        }
        vec![(&["custom"], Some(json!(custom)))]
    }

    /// Shows `row` slid to `to` while it is held there.
    fn drag_setting(&mut self, row: Row, to: f32, cx: &mut Context<Self>) {
        let changes = self.slide_changes(row, to);
        let Some(window) = &mut self.settings_window else { return };
        window.keys = false;
        window.typed = None;
        window.cursor = Some(SettingsFocus::Row(row));
        if settings::get().recovery.is_some() {
            window.drag = Some((row, changes));
        } else if let Ok(settings) = settings::with(changes.clone()) {
            window.drag = Some((row, changes));
            settings::install(settings, true);
            settings::dress_window(cx);
            cx.refresh_windows();
        }
    }

    fn drop_setting(&mut self, cx: &mut Context<Self>) {
        if let Some((_, changes)) = self.settings_window.as_mut().and_then(|window| window.drag.take()) {
            palette::new_look();
            self.change_settings(changes, cx);
        }
    }

    fn type_color(&mut self, seed: Seed) {
        if let Some(window) = &mut self.settings_window {
            window.keys = false;
            window.cursor = Some(SettingsFocus::Row(Row::Color(seed)));
            window.typed = Some((seed, String::new()));
        }
    }

    /// Types `text` into the color that has the keys, which is set once it has all its digits.
    fn color_typed(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some((seed, digits)) = self.settings_window.as_mut().and_then(|window| window.typed.as_mut()) else { return };
        let left = 6 - digits.len();
        digits.extend(text.chars().filter(char::is_ascii_hexdigit).take(left).map(|digit| digit.to_ascii_lowercase()));
        if let (seed, Some(color)) = (*seed, settings::hex(&format!("#{digits}"))) {
            let changes = self.color_changes(seed, color);
            self.change_settings(changes, cx);
            if let Some(window) = &mut self.settings_window {
                window.typed = None;
            }
        }
    }

    /// Writes one setting to the file, after any write before it, and shows it.
    pub(super) fn set(&mut self, path: &'static [&'static str], value: Option<Value>, cx: &mut Context<Self>) {
        self.change_settings(vec![(path, value)], cx);
    }

    fn reset_desktop_configuration(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.config_dir.clone() else { return };
        let Some(shortcut_reset) = self.shortcuts.begin_desktop_reset() else { return };
        let mod_reset = self.reset_mods(dir.clone(), cx);
        if let Some(window) = &mut self.settings_window {
            window.error = None;
            window.typed = None;
            window.drag = None;
        }
        self.desktop_reset = DesktopReset::Pending;
        self.setting_write_revision += 1;
        let previous = self.setting_write.take();
        self.setting_write = Some(cx.spawn(async move |this, cx| {
            let pending = if let Some(previous) = previous { previous.await } else { Vec::new() };
            let (appearance, shortcuts, pending) = smol::unblock(move || {
                let appearance = settings::reset_appearance(&dir, &crate::ghostty::Places::here()).map(drop);
                let pending = if appearance.is_ok() { Vec::new() } else { pending };
                (appearance, shortcut_reset.write(), pending)
            }).await;
            if appearance.is_ok() {
                let _ = this.update(cx, |viewer, _| {
                    if let Some(reload) = &viewer.settings_reload {
                        let _ = reload.try_send(());
                    }
                });
            }
            let mods = mod_reset.await;
            let _ = this.update(cx, |viewer, cx| {
                let shortcut_error = shortcuts.as_ref().err().map(ToString::to_string);
                if viewer.shortcuts.finish_save(shortcuts) {
                    viewer.refresh_shortcut_menu(cx);
                }
                viewer.desktop_reset = DesktopReset::receipt(
                    appearance.as_ref().err().map(String::as_str), shortcut_error.as_deref(), mods.as_ref().err().map(AsRef::as_ref),
                );
                cx.notify();
            });
            pending
        }));
        cx.notify();
    }

    fn change_settings(&mut self, changes: Vec<Change>, cx: &mut Context<Self>) {
        if let Some(window) = &mut self.settings_window {
            window.error = None;
        }
        if !matches!(self.desktop_reset, DesktopReset::Pending) {
            self.desktop_reset = DesktopReset::Idle;
        }
        // The file may have been repaired since we last read it, even without a watcher.
        if settings::get().recovery.is_none() {
            match settings::with(changes.clone()) {
                Ok(settings) => self.show_settings(settings, cx),
                Err(error) => {
                    if let Some(window) = &mut self.settings_window {
                        window.failed(error);
                    }
                    return cx.notify();
                }
            }
        }
        let Some(dir) = self.config_dir.clone() else { return };
        self.setting_write_revision += 1;
        let revision = self.setting_write_revision;
        let previous = self.setting_write.take();
        self.setting_write = Some(cx.spawn(async move |this, cx| {
            let mut pending = if let Some(previous) = previous { previous.await } else { Vec::new() };
            pending.retain(|(path, _)| !changes.iter().any(|(changed, _)| path == changed));
            pending.extend(changes);
            let (accepted, error, pending) = smol::unblock(move || {
                let work = pending.iter().filter(|(path, _)| path.first() == Some(&"workPanel")).cloned().collect();
                match settings::write(&dir, pending) {
                    Ok(settings) => (Some(settings), None, Vec::new()),
                    Err(error) => {
                        let recovered = settings::load(&dir, &crate::ghostty::Places::here()).ok()
                            .filter(|settings| settings.recovery.is_some());
                        if recovered.is_some() { (recovered, None, Vec::new()) } else { (None, Some(error), work) }
                    }
                }
            }).await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.setting_write_revision != revision {
                    return;
                }
                if let Some(settings) = accepted {
                    viewer.see_kept(&settings, cx);
                    if !viewer.settings_window.as_ref().is_some_and(SettingsWindow::dragged) {
                        viewer.show_settings(settings, cx);
                    }
                }
                if let Some(error) = error
                    && let Some(window) = &mut viewer.settings_window
                {
                    window.failed(error);
                    cx.notify();
                }
            });
            pending
        }));
        cx.notify();
    }

    fn open_settings_file(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.config_dir.clone() else { return };
        cx.spawn(async move |_, cx| {
            let Ok(file) = smol::unblock(move || settings::ensure_file(&dir)).await else { return };
            cx.update(|cx| cx.open_with_system(&file));
        }).detach();
    }

    pub(super) fn settings_key(&mut self, stroke: &Keystroke, held: bool, on: &mut Window, cx: &mut Context<Self>) {
        let Some(window) = &mut self.settings_window else { return };
        cx.notify();
        if let Some(fonts) = &mut window.fonts {
            let last = fonts.names.len();
            let to = match stroke.key.as_str() {
                "escape" => {
                    window.fonts = None;
                    return;
                }
                "enter" => {
                    let pick = Pick { row: fonts.row, at: fonts.cursor };
                    return self.pick_setting(pick, on, cx);
                }
                "up" => fonts.cursor.saturating_sub(1),
                "down" => (fonts.cursor + 1).min(last),
                "pageup" => fonts.cursor.saturating_sub(10),
                "pagedown" => (fonts.cursor + 10).min(last),
                "home" => 0,
                "end" => last,
                // A letter goes to the next font that starts with it.
                key if key.chars().count() == 1 => {
                    let from = fonts.cursor;
                    let hit = |at: &usize| fonts.names[*at].to_lowercase().starts_with(key);
                    (from..last).find(hit).or_else(|| (0..from.min(last)).find(hit)).map_or(from, |at| at + 1)
                }
                _ => return,
            };
            fonts.cursor = to;
            fonts.scroll.scroll_to_item(to, ScrollStrategy::Nearest);
            return;
        }
        if window.drag.is_some() {
            return;
        }
        if let Some((_, digits)) = &mut window.typed {
            match stroke.key.as_str() {
                "escape" | "enter" | "tab" | "up" | "down" => window.typed = None,
                "backspace" => drop(digits.pop()),
                "v" if stroke.modifiers.secondary(cx) => {
                    let text = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
                    self.color_typed(&text, cx);
                }
                _ => self.color_typed(stroke.key_char.as_deref().unwrap_or_default(), cx),
            }
            return;
        }
        if window.tab == Tab::Mods && !matches!(stroke.key.as_str(), "tab" | "escape") {
            let buttons = window.mod_buttons.get_mut();
            match stroke.key.as_str() {
                "up" => buttons.choose(false),
                "down" => buttons.choose(true),
                "enter" | "space" if !held => {
                    if let Some(action) = buttons.activate(&window.scroll) {
                        action.run(self, cx);
                    }
                }
                _ => {}
            }
            return;
        }
        window.keys = true;
        let rows = window.tab.rows();
        let reset = window.tab == Tab::Theme && self.config_dir.is_some();
        let focus = window.cursor.or_else(|| rows.first().copied().map(SettingsFocus::Row));
        let selected = focus.and_then(|focus| focus.index(rows, reset));
        let row = selected.and_then(|at| rows.get(at).copied());
        match stroke.key.as_str() {
            "escape" => self.settings_window = None,
            "tab" => {
                let (at, count) = (at(&Tab::ALL, &window.tab), Tab::ALL.len());
                let step = if stroke.modifiers.shift { count - 1 } else { 1 };
                self.show_settings_tab(Tab::ALL[(at + step) % count]);
            }
            key @ ("up" | "down") => {
                let end = rows.len().saturating_sub(usize::from(!reset));
                let index = selected.map_or(0, |at| if key == "up" { at.saturating_sub(1) } else { (at + 1).min(end) });
                window.cursor = rows.get(index).copied().map(SettingsFocus::Row)
                    .or_else(|| reset.then_some(SettingsFocus::ResetDesktop));
            }
            "enter" | "space" if !held && reset && focus == Some(SettingsFocus::ResetDesktop) => {
                self.reset_desktop_configuration(cx);
            }
            "enter" | "space" if let Some(row) = row.filter(|row| row.font().is_some()) => self.open_fonts(row, cx),
            "enter" | "space" if let Some(Row::Color(seed)) = row => self.type_color(seed),
            key @ ("left" | "right") if let Some(row) = row.filter(|row| row.slides()) => {
                let Some(seeds) = &settings::get().look.seeds else { return };
                let now = match row {
                    Row::Axis(seed, axis) => seed.slid(window.seed(seed, seeds), axis, seeds.light()),
                    Row::Contrast => seeds.contrast / 100.,
                    _ => seeds.corners / ROUNDEST,
                };
                let step = if row == Row::Corners { 1. / ROUNDEST } else if stroke.modifiers.shift { 0.1 } else { 0.01 };
                let changes = self.slide_changes(row, (now + if key == "left" { -step } else { step }).clamp(0., 1.));
                self.change_settings(changes, cx);
            }
            key @ ("left" | "right" | "enter" | "space") if let Some(row) = row => {
                let back = key == "left";
                let at = if row == Row::TerminalSize {
                    usize::from(!back)
                } else {
                    let (labels, current) = self.choices(row);
                    if row.toggle() {
                        1 - current
                    } else if back {
                        current.saturating_sub(1)
                    } else {
                        (current + 1).min(labels.len() - 1)
                    }
                };
                if row.font().is_none() && !row.slides() && !matches!(row, Row::Color(_)) {
                    self.pick_setting(Pick { row, at }, on, cx);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_focus_does_not_follow_a_replaced_button() {
        let mut buttons = ModButtons::default();
        let scroll = ScrollHandle::new();
        let before = ModButton::Turn { name: "sample.js".into(), on: false };
        let after = ModButton::Turn { name: "sample.js".into(), on: true };

        let row = ModLocation::Row(1);
        buttons.draw(&before, row, &mut None, &scroll);
        buttons.choose(true);
        let mut previous = buttons.begin_render();
        assert!(buttons.draw(&before, row, &mut previous, &scroll));

        let mut previous = buttons.begin_render();
        assert!(!buttons.draw(&after, row, &mut previous, &scroll));
        assert!(buttons.focus.is_none());

        let mut previous = buttons.begin_render();
        assert!(!buttons.draw(&before, row, &mut previous, &scroll));
    }

    #[test]
    fn reset_is_keyboard_reachable_when_the_mods_list_is_empty() {
        let mut buttons = ModButtons::default();
        let scroll = ScrollHandle::new();
        let reset = ModButton::ResetDesktop;
        buttons.draw(&reset, ModLocation::Footer, &mut None, &scroll);
        buttons.choose(true);
        assert!(buttons.activate(&scroll).is_none());

        let mut previous = buttons.begin_render();
        assert!(buttons.draw(&reset, ModLocation::Footer, &mut previous, &scroll));
        assert!(matches!(buttons.activate(&scroll), Some(ModButton::ResetDesktop)));
    }

    #[test]
    fn a_disappearing_theme_row_does_not_select_reset() {
        let accent = SettingsFocus::Row(Row::Color(Seed::Accent));
        let common = [Row::Theme, Row::Accent];
        assert_eq!(accent.index(&common, true), None);
        assert_eq!(SettingsFocus::ResetDesktop.index(&common, true), Some(common.len()));
        assert_eq!(SettingsFocus::ResetDesktop.index(&common, false), None);
    }

    #[test]
    fn desktop_reset_receipt_names_each_failed_part() {
        let appearance = "settings.json is read only";
        let shortcuts = "shortcuts.json is read only";
        let mods = "mod storage is read only";
        for (inputs, failed) in [
            ((None, None, None), &[][..]),
            ((Some(appearance), None, None), &[("appearance", appearance)][..]),
            ((None, Some(shortcuts), None), &[("shortcuts", shortcuts)][..]),
            ((None, None, Some(mods)), &[("mods", mods)][..]),
            ((Some(appearance), Some(shortcuts), Some(mods)), &[("appearance", appearance), ("shortcuts", shortcuts), ("mods", mods)][..]),
        ] {
            let (message, color) = DesktopReset::receipt(inputs.0, inputs.1, inputs.2).message().unwrap();
            assert_eq!(color == crate::palette::ERROR, !failed.is_empty(), "{message}");
            for &(part, error) in failed {
                assert!(message.contains(part) && message.contains(error), "{message}");
            }
        }
    }
}
