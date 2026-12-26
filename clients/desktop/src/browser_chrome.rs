use super::miniature::Pen;
use super::{
    Availability, CanvasHit, ChromeTextSize, Tool, Viewer, browser_host::Go, browser_verbs, chrome_heading, focus, modal, paint, pixels, shortcut,
    stroke, titled, xy,
};
use crate::answering::Pasted;
use crate::clipboard;
use crate::palette::{ERROR, FOCUS_RING, HAIRLINE, HIGHLIGHT, INK, MUTED, PANEL, RAISED, TILE, rgb};
use crate::text_input::{self, Composition, Key, LINE, TextInput, Waiting, utf16_bytes};
use easl_desktop::browser_surface::PageState;
use easl_desktop::{
    BoardObject, BrowserCommand, EditAction, Frame, Kind, ReviewChange, TransportError, browser_call,
};
use gpui::{
    Bounds, ClipboardItem, Context, CursorStyle, Div, ElementInputHandler, Entity,
    EntityInputHandler, Keystroke, MouseButton, MouseDownEvent, Pixels, Point, SharedString,
    Subscription, UTF16Selection, Window, canvas, div, prelude::*, px, };
use smol::channel::{self, Sender};
use std::{collections::HashMap, ops::Range};

pub(super) const HEIGHT: f64 = 28.;
/// A new page's size, as Swift has it.
pub(super) const NEW_BROWSER: [f64; 2] = [1000., 726.];
const URL_BYTES: usize = 16 * 1024;
const INVALID_URL: &str = "Not an address";

#[derive(Default)]
pub(super) struct Chrome {
    field: Option<Field>,
    commands: HashMap<String, CommandState>,
    next: u64,
}

struct Field {
    target: Destination,
    input: Entity<AddressInput>,
    _redraw: Subscription,
    error: Option<&'static str>,
    submit_after_paste: bool,
}

enum Destination {
    New(Frame, u64),
    /// For a new changes tile, or for the one that then compares with it.
    ReviewBranch(u64, Option<String>),
    /// The name of a new profile for the tile.
    Profile(u64, String),
    Tile { id: String, popup: bool },
}

enum CommandState {
    Pending { token: u64, _cancel: Sender<()> },
    Failed(SharedString),
}

impl Chrome {
    pub(super) fn active(&self) -> bool {
        self.field.is_some()
    }

    pub(super) fn reset(&mut self) {
        self.field = None;
        self.commands.clear();
    }

    fn pending(&self, id: &str) -> bool {
        matches!(self.commands.get(id), Some(CommandState::Pending { .. }))
    }

    fn completed(&mut self, id: String, token: u64, result: Result<(), TransportError>) -> bool {
        if !matches!(self.commands.get(&id), Some(CommandState::Pending { token: current, .. }) if *current == token)
        {
            return false;
        }
        match result {
            Ok(()) => {
                self.commands.remove(&id);
            }
            Err(error) => {
                let message = match error {
                    TransportError::Server { message, .. } => message,
                    error => error.to_string(),
                };
                self.commands
                    .insert(id, CommandState::Failed(super::short_line(&message).into()));
            }
        }
        true
    }
}

struct AddressInput {
    text: TextInput,
    composing: Composition,
    waiting: Waiting<TextInput>,
    session: u64,
}

impl Drop for AddressInput {
    fn drop(&mut self) {
        if !self.waiting.is_empty() {
            clipboard::abandon(self.session);
        }
    }
}

impl AddressInput {
    fn new(text: String, session: u64) -> Self {
        let mut text = TextInput::limited(text, LINE, URL_BYTES);
        text.select_all();
        Self {
            text,
            composing: Composition::default(),
            waiting: Waiting::default(),
            session,
        }
    }

    fn accept_composition(&mut self) -> bool {
        self.composing
            .try_accept(|at, text| self.waiting.type_text(&mut self.text, at, text).is_some())
    }
}

impl EntityInputHandler for AddressInput {
    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        true
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.composing.visible(&self.text);
        let bytes = utf16_bytes(&text, range);
        let start = text[..bytes.start].encode_utf16().count();
        let slice = &text[bytes];
        *adjusted = Some(start..start + slice.encode_utf16().count());
        Some(slice.to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let range = if let Some(mark) = self.composing.selected(&self.text) {
            return Some(UTF16Selection {
                range: mark,
                reversed: false,
            });
        } else {
            let range = self.text.selection();
            let units = |at| self.text.text()[..at].encode_utf16().count();
            units(range.start)..units(range.end)
        };
        Some(UTF16Selection {
            range,
            reversed: self.text.reversed(),
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.composing.range(&self.text)
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.composing.is_empty() {
            if cfg!(target_os = "macos") {
                self.accept_composition();
            } else {
                self.composing.unmark();
            }
            cx.notify();
        }
    }

    fn paste(&mut self, _: ClipboardItem, _: &mut Window, _: &mut Context<Self>) {}

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = if text_input::chorded(window.modifiers()) {
            self.composing.unmark()
        } else {
            self.composing
                .try_commit(&mut self.text, range, text, |input, at, text| {
                    self.waiting.type_text(input, at, text).is_some()
                })
                .unwrap_or(false)
        };
        if changed {
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text.len() <= URL_BYTES
            && self
                .composing
                .mark(&self.text, range, text, selected, cfg!(target_os = "macos"))
        {
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

/// The board edit writes the URL directly into props, rather than through WebKit's address bar.
fn address(text: &str, blank_allowed: bool) -> Option<String> {
    if text.trim().is_empty() && blank_allowed {
        return Some("about:blank".into());
    }
    browser_verbs::address(text)
}

pub(super) fn visible(frame: Frame, zoom: f64) -> bool {
    titled(frame, zoom) && fits(frame, zoom)
}

/// Whether a tile whose `frame` on screen is at `zoom` has room for the bar.
pub(super) fn fits(frame: Frame, zoom: f64) -> bool {
    super::holds(frame, zoom, 108., super::PREVIEW_HEIGHT + HEIGHT)
}

fn render_address(field: &Field, keyboard: &gpui::FocusHandle, cx: &Context<Viewer>) -> Div {
    let entity = &field.input;
    let input = entity.read(cx);
    let (keyboard, entity) = (keyboard.clone(), entity.clone());
    div()
        .relative()
        .size_full()
        .min_w_0()
        .overflow_hidden()
        .cursor(CursorStyle::IBeam)
        .child(text_input::render(
            &input.text,
            input.composing.composing(),
            true,
            match field.target {
                Destination::ReviewBranch(..) => "Default branch",
                Destination::Profile(..) => "Work",
                Destination::New(..) | Destination::Tile { .. } => "https://example.com",
            },
        ))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    window.handle_input(&keyboard, ElementInputHandler::new(bounds, entity), cx);
                },
            )
            .absolute()
            .inset_0(),
        )
}

/// What a button of the bar does, drawn as the canvas's own tools are.
#[derive(Clone, Copy)]
enum Mark {
    Back,
    Forward,
    Reload,
    Stop,
}

/// The buttons of the bar, and whether the page can do what each does. Of a page that nobody here has
/// seen, the board does not say where it can go.
fn buttons(page: Option<&PageState>) -> [(Mark, bool); 3] {
    let can = |known: fn(&PageState) -> bool| page.is_none_or(known);
    [
        (Mark::Back, can(|page| page.back)),
        (Mark::Forward, can(|page| page.forward)),
        (if page.is_some_and(|page| page.loading) { Mark::Stop } else { Mark::Reload }, true),
    ]
}

fn address_of<'a>(object: &'a BoardObject, page: Option<&'a PageState>) -> &'a str {
    page.and_then(|page| page.url.as_deref()).or(object.full_text()).filter(|url| !url.is_empty()).unwrap_or("Address")
}

/// Draws the bar in the picture of the tile of `object`, where `browser_chrome_tile` has it.
pub(super) fn draw_small(object: &BoardObject, page: Option<&PageState>, live: bool, chrome: ChromeTextSize, pen: &mut Pen<'_>) {
    let scale = f64::from(f32::from(chrome.px(1.)));
    let (point, height, gap, button) = (pen.point(), pen.whole(HEIGHT), pen.whole(4.), pen.whole(22.));
    let bar = Frame { x: 1., y: 1. + pen.whole(super::TILE_HEADER), w: object.frame.w - 2., h: height };
    pen.fill(bar, RAISED);
    pen.fill(Frame { y: bar.y + height - point, h: point, ..bar }, HAIRLINE);
    let middle = |side: f64| bar.y + (height - point - side) / 2.;
    let side = 13. * scale;
    for (n, (mark, can)) in buttons(page).into_iter().enumerate() {
        let room = pen.whole(side);
        let [x, y] = [bar.x + gap + n as f64 * (button + gap) + (button - room) / 2., middle(room)];
        let at = |[across, down]: [f32; 2]| [x as f32 + across * side as f32, y as f32 + down * side as f32];
        // The turn of Reload, as `icon` has it.
        let turn = (0..=16).map(|step| (-29. - 20.2 * step as f32).to_radians()).map(|angle| [0.5 + 0.37 * angle.cos(), 0.5 + 0.37 * angle.sin()]);
        let turn: Vec<_> = matches!(mark, Mark::Reload).then_some(turn).into_iter().flatten().map(at).collect();
        pen.within([x, y], |pen| {
            for line in mark.lines().iter().map(|line| line.iter().copied().map(at).collect()).chain(Some(turn)) {
                pen.line(line, side * 0.108, if live && can { INK } else { MUTED });
            }
        });
    }
    let tall = pen.whole((22. * scale).min(26.));
    let x = bar.x + gap + 3. * (button + gap);
    let field = Frame { x, y: middle(tall), w: pen.right() - gap - x, h: tall };
    pen.rounded(field, 4., TILE, Some(HAIRLINE));
    let style = pen.style(false, gpui::FontWeight::NORMAL, [11. * scale, tall - 2. * point], MUTED);
    pen.words(super::short_line(address_of(object, page)), style, [field.x + point + gap, field.y + point], field.w - 2. * (point + gap), 1);
}

impl Mark {
    fn lines(self) -> &'static [&'static [[f32; 2]]] {
        match self {
            Self::Back => &[&[[0.62, 0.14], [0.26, 0.5], [0.62, 0.86]]],
            Self::Forward => &[&[[0.38, 0.14], [0.74, 0.5], [0.38, 0.86]]],
            Self::Stop => &[&[[0.2, 0.2], [0.8, 0.8]], &[[0.8, 0.2], [0.2, 0.8]]],
            Self::Reload => &[&[[0.86, 0.08], [0.86, 0.34], [0.6, 0.34]]],
        }
    }

    fn icon(self, color: u32, side: Pixels) -> impl IntoElement {
        canvas(|_, _, _| {}, move |bounds, (), window, _| {
            let at = |[x, y]: [f32; 2]| bounds.origin + gpui::point(side * x, side * y);
            let mut path = stroke(f32::from(side) * 0.108);
            if let Self::Reload = self {
                path.move_to(at([0.82, 0.32]));
                path.arc_to(gpui::point(side * 0.37, side * 0.37), px(0.), true, false, at([0.87, 0.55]));
            }
            for line in self.lines() {
                path.move_to(at(line[0]));
                for &next in &line[1..] {
                    path.line_to(at(next));
                }
            }
            paint(window, path.build(), color);
        }).size(side)
    }
}

impl Viewer {
    pub(super) fn sync_browser_chrome(&mut self) {
        let Some(scene) = self
            .scene
            .as_ref()
            .filter(|scene| !scene.closed && matches!(self.availability, Availability::Live))
        else {
            self.browser_chrome.reset();
            return;
        };
        let has_browser = |id: &str| {
            scene
                .object(id)
                .is_some_and(|tile| tile.kind == Kind::Browser)
        };
        self.browser_chrome.commands.retain(|id, _| has_browser(id));
        if self
            .browser_chrome
            .field
            .as_ref()
            .is_some_and(|field| match &field.target {
                Destination::New(_, epoch) | Destination::ReviewBranch(epoch, _) => *epoch != scene.epoch,
                Destination::Profile(epoch, id) => *epoch != scene.epoch || !has_browser(id),
                Destination::Tile { id, .. } => !has_browser(id),
            })
        {
            self.browser_chrome.field = None;
        }
    }

    pub(super) fn new_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(epoch) = self.edit_scene().map(|scene| scene.epoch) else {
            self.edits.notice = Some("Board editing is unavailable.".into());
            cx.notify();
            return;
        };
        if self.edits.busy() {
            return;
        }
        let frame = self.new_tile_frame(NEW_BROWSER, window);
        self.open_browser_field(Destination::New(frame, epoch), String::new(), window, cx);
    }

    /// Asks what to compare with, in a new changes tile or in `tile`.
    pub(super) fn review_branch(&mut self, tile: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(epoch) = self.review_epoch() {
            self.open_browser_field(Destination::ReviewBranch(epoch, tile), String::new(), window, cx);
        } else {
            cx.notify();
        }
    }

    /// Asks for the name of a profile that no tile has yet, and has the page of `tile` in it.
    pub(super) fn new_profile(&mut self, tile: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(epoch) = self.edit_scene().map(|scene| scene.epoch) {
            self.open_browser_field(Destination::Profile(epoch, tile), String::new(), window, cx);
        }
    }

    /// Has the board keep what the user set of the page of `tile`.
    pub(super) fn set_page(&mut self, tile: &str, change: ReviewChange, cx: &mut Context<Self>) {
        if self.edit_scene().is_some() {
            self.edits.queue_review(tile, change);
            self.drain_edits();
            cx.notify();
        }
    }

    pub(super) fn focus_browser_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.selection.single().map(str::to_owned) {
            self.edit_browser_address(&id, window, cx);
        }
    }

    pub(super) fn reload_browser(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.selection.single().map(str::to_owned) {
            self.run_browser_command(id, BrowserCommand::Reload, cx);
        }
    }

    fn edit_browser_address(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.availability, Availability::Live)
            || self.drawer
            || self.browser_chrome.pending(id)
            || self.browsers.dialog().is_some()
        {
            return;
        }
        if self.browser_chrome.field.as_ref().is_some_and(
            |field| matches!(&field.target, Destination::Tile { id: current, .. } if current == id),
        ) {
            return;
        }
        let Some(object) = self
            .scene
            .as_ref()
            .and_then(|scene| scene.object(id))
            .filter(|tile| tile.kind == Kind::Browser)
        else {
            return;
        };
        let shown = self.browsers.page(object).and_then(|page| page.url.clone());
        let url = shown.or_else(|| object.full_text().map(str::to_owned)).unwrap_or_default();
        let viewport = self.viewport(window);
        let frame = object.frame;
        let screen = self.camera.screen_frame(frame);
        if !viewport.intersects(screen) {
            focus(&mut self.camera, frame, viewport);
        }
        let screen = self.camera.screen_frame(frame);
        let popup =
            !visible(screen, self.camera.zoom()) || screen.y + 1. + super::TILE_HEADER * self.camera.zoom() < viewport.y;
        self.selection.select(id);
        self.open_browser_field(
            Destination::Tile {
                id: id.to_owned(),
                popup,
            },
            url,
            window,
            cx,
        );
    }

    fn open_browser_field(
        &mut self,
        target: Destination,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialogs().into_iter().any(|open| open) && !self.browser_chrome.active() {
            return;
        }
        self.leave_tile(window, cx);
        self.space_down = false;
        self.drag = None;
        self.overlay_click = false;
        let session = self.answering.stretch();
        let input = cx.new(|_| AddressInput::new(text, session));
        let redraw = cx.observe(&input, |_, _, cx| cx.notify());
        self.browser_chrome.field = Some(Field {
            target,
            input,
            _redraw: redraw,
            error: None,
            submit_after_paste: false,
        });
        window.notify_text_input_changed(&self.keyboard);
        cx.notify();
    }

    pub(super) fn dismiss_browser_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .browser_chrome
            .field
            .as_ref()
            .is_some_and(|field| matches!(field.target, Destination::Tile { popup: false, .. }))
        {
            self.close_browser_field(window, cx);
        }
    }

    fn close_browser_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.browser_chrome.field = None;
        window.notify_text_input_changed(&self.keyboard);
        cx.notify();
    }

    fn submit_browser_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = &mut self.browser_chrome.field else {
            return;
        };
        if !field.input.read(cx).waiting.is_empty() {
            field.submit_after_paste = true;
            return;
        }
        let value = field.input.update(cx, |input, _| {
            if !input.accept_composition() {
                return None;
            }
            let text = input.text.text();
            match field.target {
                Destination::ReviewBranch(..) => Some(text.trim().to_owned()),
                Destination::Profile(..) => Some(text.trim().to_owned()).filter(|name| !name.is_empty()),
                Destination::New(..) => address(text, true),
                Destination::Tile { .. } => address(text, false),
            }
        });
        let Some(value) = value else {
            field.error = match field.target {
                Destination::ReviewBranch(..) => return,
                Destination::Profile(..) => Some("Enter a name."),
                Destination::New(..) | Destination::Tile { .. } => Some(INVALID_URL),
            };
            return cx.notify();
        };
        let field = self.browser_chrome.field.take().unwrap();
        window.notify_text_input_changed(&self.keyboard);
        match field.target {
            Destination::New(frame, epoch) => {
                if self.edits.busy() || self.edit_scene().is_none_or(|scene| scene.epoch != epoch) {
                    return;
                }
                self.tool = Tool::Select;
                let edit = self
                    .edits
                    .author(epoch, EditAction::CreateBrowser { frame, url: value, drawer: self.browsers.machine() });
                self.send_edit(edit);
            }
            Destination::Tile { id, .. } => {
                self.run_browser_command(id, BrowserCommand::Navigate(value), cx)
            }
            Destination::Profile(epoch, tile) => {
                if self.edit_scene().is_some_and(|scene| scene.epoch == epoch && !scene.closed) {
                    self.set_page(&tile, ReviewChange::Profile(Some(value)), cx);
                }
            }
            Destination::ReviewBranch(epoch, tile) => {
                if self.edit_scene().is_some_and(|scene| scene.epoch == epoch && !scene.closed) {
                    let base = if value.is_empty() { "merge-base" } else { &value };
                    match tile {
                        Some(tile) => self.compare_with(&tile, base),
                        None => self.review_changes(base, window, cx),
                    }
                }
            }
        }
        cx.notify();
    }

    pub(super) fn browser_chrome_key(
        &mut self,
        typed: &Keystroke,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(field) = &mut self.browser_chrome.field else {
            return false;
        };
        if let Some(key @ ("enter" | "escape")) = shortcut(typed) {
            cx.stop_propagation();
            if !held {
                if key == "enter" {
                    self.submit_browser_field(window, cx);
                } else {
                    self.close_browser_field(window, cx);
                }
                self.latch_key();
            }
            return true;
        }
        let Some(action) = field.input.read(cx).text.key(typed) else {
            // Leave printable keys to the platform input handler, not to the canvas.
            if text_input::chorded(typed.modifiers) {
                cx.stop_propagation();
            }
            return true;
        };
        cx.stop_propagation();
        field.error = None;
        let session = field.input.read(cx).session;
        match action {
            Key::Kept => {}
            Key::Edit(edit) => {
                field.input.update(cx, |input, _| {
                    if !input.composing.unmark() || !matches!(edit, text_input::Edit::Erase(_)) {
                        input.waiting.edit(&mut input.text, edit);
                    }
                });
                window.notify_text_input_changed(&self.keyboard);
            }
            Key::Copy => clipboard::write(cx, field.input.read(cx).text.selected().into()).detach(),
            Key::Cut => {
                let (text, id) = field.input.update(cx, |input, _| {
                    input.composing.unmark();
                    (
                        input.text.selected().to_owned(),
                        input.waiting.cut(&mut input.text),
                    )
                });
                Self::cut(window, cx, text, move |viewer, text, window, cx| {
                    viewer.browser_address_paste(session, id, text, window, cx)
                });
            }
            Key::Paste => {
                let id = field.input.update(cx, |input, _| {
                    input.composing.unmark();
                    input.waiting.paste(&mut input.text)
                });
                let read = clipboard::text(cx, session, id);
                cx.spawn_in(window, async move |viewer, cx| {
                    let pasted = read.await.map(Pasted::into_line);
                    let _ = viewer.update_in(cx, |viewer, window, cx| {
                        if viewer.browser_address_paste(session, id, pasted, window, cx) {
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
        cx.notify();
        true
    }

    fn browser_address_paste(
        &mut self,
        session: u64,
        id: u64,
        text: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(field) = self
            .browser_chrome
            .field
            .as_mut()
            .filter(|field| field.input.read(cx).session == session)
        else {
            return false;
        };
        let ready = field.input.update(cx, |input, _| {
            let mut keep = input.composing.held();
            let heard = input
                .waiting
                .came(&mut input.text, id, text, keep.as_mut_slice());
            input.composing.moved(&input.text, keep);
            if heard.is_some_and(|heard| heard.full) {
                field.error = Some(match field.target {
                    Destination::ReviewBranch(..) => "The ref is too long.",
                    Destination::Profile(..) => "The name is too long.",
                    Destination::New(..) | Destination::Tile { .. } => "The URL is too long.",
                });
            }
            input.waiting.is_empty()
        });
        if ready && std::mem::take(&mut field.submit_after_paste) && field.error.is_none() {
            self.submit_browser_field(window, cx);
        }
        true
    }

    fn run_browser_command(&mut self, id: String, command: BrowserCommand, cx: &mut Context<Self>) {
        if !matches!(self.availability, Availability::Live)
            || self.browsers.dialog().is_some()
            || !self
                .scene
                .as_ref()
                .and_then(|scene| scene.object(&id))
                .is_some_and(|object| object.kind == Kind::Browser)
            || self.browser_chrome.pending(&id)
        {
            return;
        }
        if let Some(scene) = &self.scene
            && let Some(object) = scene.object(&id)
            && self.browsers.go(object, match &command {
                BrowserCommand::Navigate(url) => Go::To(url.clone()),
                BrowserCommand::Back => Go::Back,
                BrowserCommand::Forward => Go::Forward,
                BrowserCommand::Reload => Go::Reload,
            })
        {
            cx.notify();
            return;
        }
        let Some(link) = self.browsers.link.clone() else {
            return;
        };
        let (cancel, cancelled) = channel::bounded(1);
        self.browser_chrome.next += 1;
        let token = self.browser_chrome.next;
        self.browser_chrome.commands.insert(
            id.clone(),
            CommandState::Pending {
                token,
                _cancel: cancel,
            },
        );
        let call_id = id.clone();
        let work = cx
            .background_executor()
            .spawn(async move { browser_call(&link, &call_id, command, cancelled).await });
        cx.spawn(async move |viewer, cx| {
            let result = work.await;
            let _ = viewer.update(cx, |viewer, cx| {
                if viewer.browser_chrome.completed(id, token, result) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn chrome_press(&self, id: &str, event: &MouseDownEvent) -> bool {
        if event.button != MouseButton::Left
            || self.tool != Tool::Select
            || self.space_down
            || self.drawer
            || event.modifiers.shift
            || !matches!(self.availability, Availability::Live)
        {
            return false;
        }
        let field = self.browser_chrome.field.as_ref();
        if self.dialogs().into_iter().any(|open| open)
            && !field.is_some_and(|f| matches!(f.target, Destination::Tile { popup: false, .. }))
        {
            return false;
        }
        self.scene
            .as_ref()
            .and_then(|scene| {
                Self::object_at(
                    scene,
                    self.camera,
                    CanvasHit::Select { shapes: false },
                    self.edits.preview(),
                    xy(event.position),
                    self.active_group(scene).map(BoardObject::members),
                )
            })
            .is_some_and(|object| object.id == id)
    }

    pub(super) fn browser_chrome_tile(
        &self,
        object: &BoardObject,
        frame: Frame,
        zoom: f64,
        cx: &Context<Self>,
    ) -> Option<Div> {
        if object.kind != Kind::Browser || !visible(frame, zoom) {
            return None;
        }
        let chrome = self.chrome_text();
        let id = &object.id;
        let field = self.browser_chrome.field.as_ref().filter(|field| matches!(&field.target, Destination::Tile { id: current, popup: false } if current == id));
        let busy = self.browser_chrome.pending(id);
        let live = matches!(self.availability, Availability::Live);
        let scale = zoom as f32;
        let size = |base: f32| px(base * scale);
        let mut bar = div()
            .absolute()
            .left(px(1.))
            .right(px(1.))
            .top(pixels(1. + super::TILE_HEADER * zoom))
            .h(pixels(HEIGHT * zoom))
            .flex()
            .items_center()
            .gap(size(4.))
            .px(size(4.))
            .bg(rgb(RAISED))
            .border_b_1()
            .border_color(rgb(HAIRLINE));
        let page = self.browsers.page(object);
        for (mark, can) in buttons(page) {
            let id = id.clone();
            let usable = live && !busy && can;
            bar = bar.child(
                div()
                    .size(size(22.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(size(4.))
                    .child(mark.icon(if usable { INK } else { MUTED }, chrome.px(13. * scale)))
                    .when(live && !busy, |button| {
                        button
                            .when(usable, |button| button.cursor_pointer().hover(|button| button.bg(rgb(HIGHLIGHT))))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                                    if !viewer.chrome_press(&id, event) {
                                        return;
                                    }
                                    cx.stop_propagation();
                                    viewer.dismiss_browser_address(window, cx);
                                    let command = match mark {
                                        _ if !can => return,
                                        Mark::Back => BrowserCommand::Back,
                                        Mark::Forward => BrowserCommand::Forward,
                                        Mark::Reload => BrowserCommand::Reload,
                                        Mark::Stop => {
                                            if let Some(object) = viewer.scene.as_ref().and_then(|scene| scene.object(&id)) {
                                                viewer.browsers.halt(object);
                                            }
                                            return;
                                        }
                                    };
                                    viewer.run_browser_command(id.clone(), command, cx);
                                }),
                            )
                    }),
            );
        }
        let field_frame = div()
            .h(chrome.px(22. * scale).min(size(26.)))
            .flex_1()
            .min_w_0()
            .px(size(4.))
            .rounded(size(4.))
            .border_1()
            .border_color(rgb(if field.is_some() {
                FOCUS_RING
            } else {
                HAIRLINE
            }))
            .bg(rgb(TILE))
            .text_size(chrome.px(11. * scale))
            .flex()
            .items_center()
            .overflow_hidden();
        let target = id.clone();
        bar = bar.child(
            field_frame
                .child(if let Some(field) = field {
                    render_address(field, &self.keyboard, cx)
                } else {
                    div()
                        .w_full()
                        .truncate()
                        .text_color(rgb(MUTED))
                        .child(super::ZoomText::new(super::short_line(address_of(object, page)), scale))
                })
                .when(live && !busy, |button| {
                    button.cursor(CursorStyle::IBeam).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                            if !viewer.chrome_press(&target, event) {
                                return;
                            }
                            cx.stop_propagation();
                            viewer.edit_browser_address(&target, window, cx);
                        }),
                    )
                }),
        );
        let feedback = if let Some(error) = field.and_then(|field| field.error) {
            Some(SharedString::from(error))
        } else if let Some(CommandState::Failed(error)) = self.browser_chrome.commands.get(id) {
            Some(error.clone())
        } else {
            None
        };
        Some(bar.children(feedback.map(|text| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(pixels(HEIGHT * zoom))
                .bg(rgb(PANEL))
                .px(size(8.))
                .py(size(4.))
                .text_color(rgb(ERROR))
                .text_size(chrome.px(11. * scale))
                .child(super::ZoomText::new(text, scale))
        })))
    }

    pub(super) fn browser_chrome_overlay(&self, cx: &Context<Self>) -> Option<Div> {
        let field = self.browser_chrome.field.as_ref()?;
        let chrome = self.chrome_text();
        let (title, submit, placeholder) = match field.target {
            Destination::New(..) => (
                "New Browser Tile",
                "Create Browser Tile",
                "Leave empty to open a blank page.",
            ),
            Destination::Tile { popup: true, .. } => {
                ("Browser Address", "Go", "Enter the page URL.")
            }
            Destination::Profile(..) => ("New Profile", "Use Profile", "Its own cookies and logins."),
            Destination::ReviewBranch(_, None) => ("Review Branch", "Review", ""),
            Destination::ReviewBranch(_, Some(_)) => ("Compare With", "Compare", "A commit, branch, or tag."),
            _ => return None,
        };
        Some(modal(
            div()
                .max_w(chrome.px(460.))
                .text_size(chrome.px(15.))
                .child(chrome_heading(title, chrome))
                .child(super::field_frame(true).h(chrome.px(32.)).text_size(chrome.px(13.))
                    .child(render_address(field, &self.keyboard, cx)))
                .children(field.error.or((!placeholder.is_empty()).then_some(placeholder)).map(|message| {
                    div()
                        .text_size(chrome.px(12.))
                        .text_color(rgb(if field.error.is_some() { ERROR } else { MUTED }))
                        .child(message)
                }))
                .child(div().flex_none().flex().justify_end().child(super::connect::button(submit, false, true)
                    .h(chrome.px(32.))
                    .text_size(chrome.px(13.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            viewer.submit_browser_field(window, cx);
                            viewer.overlay_click = true;
                        }),
                    ))),
            64.,
            cx,
            |viewer| viewer.browser_chrome.field = None,
        ))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::browser_tiles::tests::{next_event, with_page};
    use super::*;
    use easl_desktop::{EditOutcome, Scene};
    use gpui::{Modifiers, point};
    use serde_json::json;

    fn key(name: &str, modifiers: Modifiers) -> Keystroke {
        Keystroke {
            key: name.into(),
            key_char: None,
            modifiers,
        }
    }

    fn snapshot(url: Option<&str>, rev: u64) -> Scene {
        let objects: Vec<_> = url
            .into_iter()
            .map(|url| {
                json!({
                    "id":"obj_page","type":"browser","rev":rev,"z":0,
                    "frame":{"x":0,"y":0,"w":300,"h":200},"props":{"url":url}
                })
            })
            .collect();
        Scene::from_snapshot(
            serde_json::from_str(&json!({
                "board":"brd_page", "opening":"open_page", "root":"/board", "revision":rev, "objects":objects
            }).to_string()).unwrap()
        )
    }

    /// What is typed next would run as shortcuts otherwise.
    #[test]
    fn a_ref_to_compare_with_is_asked_for_while_an_edit_is_saved_and_waits_for_it() {
        with_page(|cx, handle, _events| {
            handle
                .update(cx, |viewer, window, cx| {
                    let snapshot = json!({
                        "board":"brd_page", "opening":"open_page", "root":"/board", "revision":1, "objects":[{
                            "id":"obj_changes","type":"changes","rev":1,"z":0,
                            "frame":{"x":0,"y":0,"w":300,"h":200},"props":{"base":"HEAD"}
                        }]
                    });
                    let [scene, shown] = [(); 2].map(|()| Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap()));
                    viewer.scene = Some(shown);
                    let _ = viewer.edits.author(scene.epoch, EditAction::Delete { id: "obj_other".into() });
                    viewer.review_branch(Some("obj_changes".into()), window, cx);
                    let field = viewer.browser_chrome.field.as_ref().expect("no field");
                    field.input.update(cx, |input, _| *input = AddressInput::new("main".into(), input.session));
                    viewer.submit_browser_field(window, cx);
                    assert!(viewer.edits.next_queued_edit(&scene).is_none(), "the edit before it is still being saved");
                    viewer.edits.finish(Ok(EditOutcome::Updated));
                    let sent = viewer.edits.next_queued_edit(&scene).expect("the ref was dropped");
                    assert!(matches!(sent.action, EditAction::Review { change: ReviewChange::Base(base), .. } if base == "main"));
                })
                .unwrap();
        });
    }

    #[test]
    fn escape_discards_the_draft_and_reopens_the_url_committed_during_editing() {
        with_page(|cx, handle, events| {
            handle
                .update(cx, |viewer, window, cx| {
                    viewer.scene = Some(snapshot(Some("https://example.com/first"), 1));
                    viewer.focus_browser_address(window, cx);
                    assert_eq!(next_event(&events), json!({"kind":"focus","on":false}));
                    let input = &viewer.browser_chrome.field.as_ref().unwrap().input;
                    input.update(cx, |input, _| {
                        input
                            .waiting
                            .type_text(&mut input.text, None, "https://example.com/draft")
                            .unwrap();
                    });
                    viewer.scene = Some(snapshot(Some("https://example.com/redirected"), 2));
                    viewer.sync_browser_chrome();

                    // A local text chord must not become a page edit or a canvas undo.
                    assert!(viewer.browser_chrome_key(
                        &key(
                            "z",
                            Modifiers {
                                control: true,
                                ..Modifiers::default()
                            }
                        ),
                        false,
                        window,
                        cx
                    ));
                    assert!(events.is_empty());
                    assert!(viewer.browser_chrome_key(
                        &key("escape", Modifiers::default()),
                        false,
                        window,
                        cx
                    ));
                    assert!(viewer.browser_chrome.commands.is_empty());
                    viewer.focus_browser_address(window, cx);
                    let input = &viewer
                        .browser_chrome
                        .field
                        .as_ref()
                        .unwrap()
                        .input
                        .read(cx)
                        .text;
                    assert_eq!(input.text(), "https://example.com/redirected");
                })
                .unwrap();
        });
    }

    #[test]
    fn browser_history_buttons_take_clicks_not_native_swipes() {
        use gpui::{MouseMoveEvent, NavigationDirection, PlatformInput};

        with_page(|cx, handle, events| {
            handle.update(cx, |viewer, _, _| {
                viewer.browsers.link = Some(easl_desktop::Link::Socket("/dev/null".into()));
            }).unwrap();
            let window: gpui::AnyWindowHandle = handle.into();
            for (x, direction) in [(16., NavigationDirection::Back), (42., NavigationDirection::Forward)] {
                let click = MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(px(x), pixels(1. + super::super::TILE_HEADER + 11.)),
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                };
                window.update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Navigate(direction), ..click.clone()
                    }), cx);
                }).unwrap();
                handle.update(cx, |viewer, _, _| {
                    assert!(!viewer.browser_chrome.pending("obj_page"));
                }).unwrap();
                // The pointer comes from somewhere else, where the tile did not have to be drawn.
                for _ in 0..2 {
                    window.update(cx, |_, window, cx| {
                        window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent {
                            position: point(px(900.), px(700.)), ..Default::default()
                        }), cx);
                    }).unwrap();
                    handle.update(cx, |viewer, _, cx| viewer.redraw(cx)).unwrap();
                    window.update(cx, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
                }
                window.update(cx, |_, window, cx| {
                    window.dispatch_event(PlatformInput::MouseDown(click), cx);
                }).unwrap();
                handle.update(cx, |viewer, _, _| {
                    assert!(viewer.browser_chrome.pending("obj_page"));
                    viewer.browser_chrome.commands.clear();
                    assert!(events.is_empty());
                }).unwrap();
            }
        });
    }

    #[test]
    fn the_toolbar_yields_to_move_and_space_and_cancels_commands_when_the_tile_leaves() {
        with_page(|cx, handle, events| {
            handle
                .update(cx, |viewer, _, _| {
                    let click = MouseDownEvent {
                        button: MouseButton::Left,
                        position: point(px(110.), pixels(1. + super::super::TILE_HEADER + 8.)),
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    };
                    assert!(viewer.chrome_press("obj_page", &click));
                    viewer.tool = Tool::Move;
                    assert!(!viewer.chrome_press("obj_page", &click));
                    assert!(!viewer.browser_press(&click));
                    viewer.tool = Tool::Select;
                    viewer.space_down = true;
                    assert!(!viewer.chrome_press("obj_page", &click));
                    assert!(!viewer.browser_press(&click));
                    assert!(events.is_empty(), "moving the canvas released page focus");

                    let (cancel, canceled) = channel::bounded(1);
                    viewer.browser_chrome.commands.insert(
                        "obj_page".into(),
                        CommandState::Pending {
                            token: 1,
                            _cancel: cancel,
                        },
                    );
                    viewer.scene = Some(snapshot(None, 2));
                    viewer.sync_browser_chrome();
                    assert!(
                        canceled.is_closed(),
                        "a deleted tile could still send its queued command"
                    );
                    assert!(!viewer.browser_chrome.completed(
                        "obj_page".into(),
                        1,
                        Err(TransportError::Unsent)
                    ));
                })
                .unwrap();
        });
    }
}
