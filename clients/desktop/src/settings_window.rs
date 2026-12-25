//! The Settings window: what `settings.json` holds, a row for each setting, over the board.
use super::style::{CONTROL, icon_button};
use super::{ChromeTextSize, Viewer, app_menu::scroll_cue, icons, modal};
use crate::palette::{ACCENT, BOARD, FLOATING, HAIRLINE, HIGHLIGHT, INK, MUTED, PANEL, RAISED, TILE, Theme, rgb};
use crate::settings::{self, Accent, Cursor, Footer, PromptBar, Side};
use gpui::{
    Context, Div, FontWeight, Keystroke, MouseButton, MouseDownEvent, ScrollStrategy, SharedString,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};
use serde_json::{Value, json};
use std::{ops::Range, rc::Rc};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Appearance,
    Terminal,
    Board,
    Shortcuts,
}

impl Tab {
    const ALL: [Self; 4] = [Self::Appearance, Self::Terminal, Self::Board, Self::Shortcuts];

    const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Terminal => "Terminal",
            Self::Board => "Board",
            Self::Shortcuts => "Shortcuts",
        }
    }

    const fn rows(self) -> &'static [Row] {
        match self {
            Self::Appearance => &[Row::Theme, Row::Accent, Row::UiFont, Row::CodeFont, Row::TextSize],
            Self::Terminal => &[Row::TerminalFont, Row::TerminalSize, Row::Cursor, Row::CopyOnSelect, Row::ClipboardWrite],
            Self::Board => &[Row::PanelSide, Row::PromptBar, Row::Footer, Row::ExpandedZoom, Row::Diagonal, Row::Lasso, Row::Updates],
            Self::Shortcuts => &[],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Theme,
    Accent,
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
    Footer,
    ExpandedZoom,
    Diagonal,
    Lasso,
    Updates,
}

impl Row {
    const fn label(self) -> &'static str {
        match self {
            Self::Theme => "Theme",
            Self::Accent => "Accent",
            Self::UiFont => "Interface font",
            Self::CodeFont => "Code font",
            Self::TextSize => "Text size",
            Self::TerminalFont => "Font",
            Self::TerminalSize => "Size",
            Self::Cursor => "Cursor",
            Self::CopyOnSelect => "Copy on select",
            Self::ClipboardWrite => "Programs can copy",
            Self::PanelSide => "Work panel",
            Self::PromptBar => "Prompt bar",
            Self::Footer => "Footer",
            Self::ExpandedZoom => "Zoom past 100%",
            Self::Diagonal => "Diagonal scrolling",
            Self::Lasso => "Lasso selection",
            Self::Updates => "Look for updates",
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

    const fn toggle(self) -> bool {
        matches!(self, Self::CopyOnSelect | Self::ClipboardWrite | Self::ExpandedZoom | Self::Diagonal | Self::Lasso | Self::Updates)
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

#[derive(Default)]
pub(super) struct SettingsWindow {
    tab: Tab,
    cursor: usize,
    /// The keys chose last, so that the row they are on shows.
    keys: bool,
    fonts: Option<Fonts>,
    error: Option<SharedString>,
}

fn index<T: PartialEq>(all: &[T], one: &T) -> usize {
    all.iter().position(|other| other == one).unwrap_or(0)
}

const CURSORS: [(Cursor, &str); 3] = [(Cursor::Block, "Block"), (Cursor::Bar, "Bar"), (Cursor::Underline, "Underline")];
const SIDES: [(Side, &str); 2] = [(Side::Left, "Left"), (Side::Right, "Right")];
const FOOTERS: [(Footer, &str); 2] = [(Footer::Slim, "Slim"), (Footer::Full, "Full")];
const BARS: [(PromptBar, &str); 2] = [(PromptBar::Auto, "When used"), (PromptBar::Always, "Always")];

/// The dialog of every page of Settings, Keyboard Shortcuts among them: the pages by name at the left,
/// and `body`, that of `current`. A press outside it calls `dismiss`, and its button `close`.
pub(super) fn dialog(
    current: Tab, body: Div, chrome: ChromeTextSize, cx: &Context<Viewer>, dismiss: fn(&mut Viewer), close: fn(&mut Viewer),
) -> Div {
    let entry = |id: usize| {
        div().id(("settings-page", id)).px_2().h(chrome.px(28.)).flex().flex_none().items_center().rounded(px(CONTROL)).cursor_pointer()
            .text_size(chrome.px(13.)).text_color(rgb(MUTED)).hover(|entry| entry.bg(rgb(HIGHLIGHT)).text_color(rgb(INK)))
    };
    let pages = div().flex().flex_col().flex_none().w(chrome.px(136.)).gap(px(2.))
        .children(Tab::ALL.into_iter().enumerate().map(|(at, tab)| {
            entry(at).when(tab == current, |entry| entry.bg(rgb(RAISED)).text_color(rgb(INK)).font_weight(FontWeight::MEDIUM))
                .child(tab.label())
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    viewer.show_settings_tab(tab);
                    cx.notify();
                }))
        }))
        .child(div().flex_1())
        .child(entry(Tab::ALL.len()).child("Open File").on_mouse_down(MouseButton::Left, cx.listener(|viewer, _: &MouseDownEvent, _, cx| {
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
        div().flex().gap_4().h(chrome.px(480.)).min_h_0().flex_shrink(1.).child(pages)
            .child(div().flex_1().min_w_0().flex().flex_col().gap_2().child(heading).child(body.flex_1().min_h_0())),
    );
    modal(panel, 72., cx, dismiss)
}

/// A theme as a small board: its canvas, a tile with a header and two lines, and the accent.
fn swatch(theme: Theme, on: bool, chrome: ChromeTextSize) -> Div {
    let color = |slot| rgb(theme.color(slot));
    div().flex().flex_col().gap_1().items_center().cursor_pointer()
        .child(div().w(px(104.)).h(px(66.)).p(px(3.)).rounded(px(9.)).border_2().border_color(rgb(if on { ACCENT } else { HAIRLINE }))
            .child(div().size_full().rounded(px(4.)).bg(color(BOARD)).p(px(8.))
                .child(div().size_full().rounded(px(3.)).border_1().border_color(color(HAIRLINE)).bg(color(TILE)).overflow_hidden()
                    .child(div().h(px(9.)).bg(color(RAISED)))
                    .child(div().p(px(4.)).flex().flex_col().gap(px(3.))
                        .child(div().h(px(2.)).w(px(44.)).bg(color(INK)))
                        .child(div().h(px(2.)).w(px(28.)).bg(color(MUTED)))
                        .child(div().h(px(3.)).w(px(14.)).rounded(px(1.)).bg(color(ACCENT)))))))
        .child(div().text_size(chrome.px(12.)).text_color(rgb(if on { INK } else { MUTED })).child(theme.label()))
}

fn segments(labels: impl IntoIterator<Item = (SharedString, bool)>, chrome: ChromeTextSize, pick: impl Fn(usize) -> Pick, cx: &Context<Viewer>) -> Div {
    well().children(labels.into_iter().enumerate().map(|(at, (label, on))| {
        let choice = pick(at);
        div().id(("segment", at)).px_2().h(chrome.px(24.)).flex().items_center().rounded(px(4.)).cursor_pointer()
            .text_size(chrome.px(12.)).text_color(rgb(if on { INK } else { MUTED }))
            .when(on, |one| one.bg(rgb(HIGHLIGHT)))
            .hover(|one| one.text_color(rgb(INK)))
            .child(label)
            .on_mouse_down(MouseButton::Left, choose(choice, cx))
    }))
}

/// What holds the choices of a setting.
fn well() -> Div {
    div().flex().items_center().p(px(1.)).gap(px(2.)).rounded(px(CONTROL)).border_1().border_color(rgb(HAIRLINE)).bg(rgb(PANEL))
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

    pub(super) fn failed(&mut self, error: String) {
        self.error = Some(error.into());
    }

    pub(super) fn render(&self, viewer: &Viewer, cx: &Context<Viewer>) -> Div {
        let chrome = viewer.chrome_text();
        let body = match &self.fonts {
            Some(fonts) => self.font_list(fonts, chrome, cx),
            None => div().flex().flex_col().gap(px(2.)).children(self.tab.rows().iter().enumerate().map(|(at, &row)| {
                div().flex().items_center().justify_between().gap_4().px_2().py(px(6.)).min_h(chrome.px(40.)).rounded(px(CONTROL))
                    .when(self.keys && at == self.cursor, |row| row.bg(rgb(RAISED)))
                    .child(div().flex_none().text_size(chrome.px(13.)).child(row.label()))
                    .child(viewer.setting(row, chrome, cx))
            })),
        };
        let body = div().flex().flex_col().gap_2()
            .child(div().id("settings-body").flex_1().min_h_0().overflow_y_scroll().child(body))
            .children(self.error.clone().map(|error| {
                div().flex_none().px_2().text_size(chrome.px(12.)).text_color(rgb(crate::palette::ERROR)).child(error)
            }));
        let close = |viewer: &mut Viewer| viewer.settings_window = None;
        dialog(self.tab, body, chrome, cx, close, close)
    }

    fn font_list(&self, fonts: &Fonts, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let (names, cursor, row) = (fonts.names.clone(), fonts.cursor, fonts.row);
        let height = chrome.px(30.);
        let list = uniform_list("fonts", names.len() + 1, cx.processor(move |_, range: Range<usize>, _, cx| {
            range.map(|at| {
                let name = at.checked_sub(1).map(|at| names[at].clone());
                div().w_full().h(height).px_2().flex().items_center().rounded(px(CONTROL)).cursor_pointer()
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
            Row::Theme => named(Theme::ALL.map(Theme::label).to_vec(), index(&Theme::ALL, &now.theme)),
            Row::Accent => (vec![SharedString::default(); Accent::ALL.len()], index(&Accent::ALL, &now.accent)),
            Row::TextSize => (
                ChromeTextSize::LEVELS.iter().map(|level| format!("{level}%").into()).collect(),
                self.chrome_text().0,
            ),
            Row::Cursor => named(CURSORS.map(|(_, name)| name).to_vec(), index(&CURSORS.map(|(one, _)| one), &now.terminal.cursor)),
            Row::PanelSide => named(SIDES.map(|(_, name)| name).to_vec(), index(&SIDES.map(|(one, _)| one), &now.work_panel.side)),
            Row::Footer => named(FOOTERS.map(|(_, name)| name).to_vec(), index(&FOOTERS.map(|(one, _)| one), &now.footer)),
            Row::PromptBar => named(BARS.map(|(_, name)| name).to_vec(), index(&BARS.map(|(one, _)| one), &now.prompt_bar)),
            _ => {
                let on = match row {
                    Row::CopyOnSelect => now.terminal.copy_on_select,
                    Row::ClipboardWrite => now.terminal.clipboard_write,
                    Row::ExpandedZoom => self.expanded_zoom(),
                    Row::Diagonal => self.diagonal_scrolling(),
                    Row::Lasso => self.lasso_selection(),
                    Row::Updates => now.updates != Some(false),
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
            return div().max_w(chrome.px(320.)).px_2().h(chrome.px(28.)).flex().items_center().rounded(px(CONTROL))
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
            Row::Theme => div().flex().gap_3().children(Theme::ALL.into_iter().enumerate().map(|(at, theme)| {
                swatch(theme, at == current, chrome).on_mouse_down(MouseButton::Left, choose(Pick { row, at }, cx))
            })),
            Row::Accent => div().flex().gap_1().children(Accent::ALL.into_iter().enumerate().map(|(at, accent)| {
                div().size(px(26.)).flex().items_center().justify_center().rounded(px(13.)).border_2().cursor_pointer()
                    .border_color(rgb(if at == current { INK } else { FLOATING }))
                    .child(div().size(px(16.)).rounded(px(8.)).bg(rgb(accent.color(settings::get().theme))))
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
            if let Some(at) = window.tab.rows().iter().position(|&one| one == row) {
                window.cursor = at;
            }
        }
        if let Some(path) = row.font() {
            let fonts = self.settings_window.as_mut().and_then(|window| window.fonts.take());
            let name = fonts.and_then(|fonts| Some(json!(fonts.names.get(at.checked_sub(1)?)?.as_ref())));
            return self.set(path, name, cx);
        }
        match row {
            Row::Theme => self.set(&["theme"], Some(json!(Theme::ALL[at])), cx),
            Row::Accent => self.set(&["accent"], Some(json!(Accent::ALL[at])), cx),
            Row::Cursor => self.set(&["terminal", "cursor"], Some(json!(CURSORS[at].0)), cx),
            Row::PanelSide => self.set(&["workPanel", "side"], Some(json!(SIDES[at].0)), cx),
            Row::Footer => self.set(&["footer"], Some(json!(FOOTERS[at].0)), cx),
            Row::PromptBar => self.set(&["promptBar"], Some(json!(BARS[at].0)), cx),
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
            Row::UiFont | Row::CodeFont | Row::TerminalFont => {}
        }
        cx.notify();
    }

    /// Writes one setting to the file, after any write before it, and shows it.
    pub(super) fn set(&mut self, path: &'static [&'static str], value: Option<Value>, cx: &mut Context<Self>) {
        match settings::with(path, value.clone()) {
            Ok(settings) => self.show_settings(settings, cx),
            Err(error) => {
                if let Some(window) = &mut self.settings_window {
                    window.failed(error);
                }
                return cx.notify();
            }
        }
        let Some(dir) = self.config_dir.clone() else { return };
        let previous = self.setting_write.take();
        self.setting_write = Some(cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            let written = smol::unblock(move || settings::write(&dir, path, value)).await;
            // What the file says now shows through the watch; here only a failure does.
            let _ = this.update(cx, |viewer, cx| {
                if let (Err(error), Some(window)) = (written, &mut viewer.settings_window) {
                    window.failed(error);
                    cx.notify();
                }
            });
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

    pub(super) fn settings_key(&mut self, stroke: &Keystroke, on: &mut Window, cx: &mut Context<Self>) {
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
        window.keys = true;
        let rows = window.tab.rows();
        let row = rows[window.cursor.min(rows.len() - 1)];
        match stroke.key.as_str() {
            "escape" => self.settings_window = None,
            "tab" => {
                let (at, count) = (index(&Tab::ALL, &window.tab), Tab::ALL.len());
                let step = if stroke.modifiers.shift { count - 1 } else { 1 };
                self.show_settings_tab(Tab::ALL[(at + step) % count]);
            }
            "up" => window.cursor = window.cursor.saturating_sub(1),
            "down" => window.cursor = (window.cursor + 1).min(rows.len() - 1),
            "enter" | "space" if row.font().is_some() => self.open_fonts(row, cx),
            key @ ("left" | "right" | "enter" | "space") => {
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
                if row.font().is_none() {
                    self.pick_setting(Pick { row, at }, on, cx);
                }
            }
            _ => {}
        }
    }
}
