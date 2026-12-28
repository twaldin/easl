//! What a tile says while it cannot show what it holds, or when that is nothing: one line of what is so, one
//! of what that is about, and a button for what may help. It has one look on every kind of tile, and is as
//! large as the title bar at every zoom of the content.
use super::{
    ChromeTextSize, Viewer, ZoomText, body_corner, browser_tiles, changes_tiles, code_tiles::{self, FOLLOW_STRIP}, image_body,
    image_tiles::Art, pixels, short_line, style::control, terminal_view,
};
use crate::palette::{HAIRLINE, HEADER, HIGHLIGHT, INK, MUTED, RAISED, TILE, rgb, tint};
use easl_desktop::{BoardObject, Direction, Frame, Kind, Problem};
use gpui::{
    Animation, AnimationExt, AnyElement, Context, Div, FontWeight, MouseButton, MouseDownEvent, SharedString, Stateful, Window, div, prelude::*, relative,
};
use std::time::Duration;

/// How high a body has to be, at 100%, for what a notice says to have two lines, for the line of what it is
/// about, for its button, and for a third line.
const LINES: f64 = 36.;
const ABOUT: f64 = 56.;
const HELP: f64 = 96.;
const MORE: f64 = 110.;
/// The strip over what a tile showed before.
const STRIP: f32 = 28.;
/// How long a tile has nothing before it says that it loads: most have their contents by then.
const PATIENCE: Duration = Duration::from_millis(600);

/// What a tile says whose page or video has no browser here to draw it.
pub(super) const NEEDS_BROWSER: &str = "Needs Chrome";
pub(super) const INSTALL: &str = if cfg!(target_os = "macos") { "Install Google Chrome" } else { "Install chromium" };

pub(super) type Help = (&'static str, fn(&mut Viewer, &str, &mut Window, &mut Context<Viewer>));

pub(super) struct Notice {
    pub(super) says: SharedString,
    /// The file, the address or the reason, which is cut at its start if it is a path.
    pub(super) about: Option<SharedString>,
    pub(super) broken: bool,
    pub(super) help: Option<Help>,
    /// What may help as well, beside it.
    pub(super) also: Option<Help>,
    /// The tile still shows what it showed before.
    pub(super) over: bool,
}

/// Has the tile read what it holds again.
pub(super) const RETRY: Help = ("Retry", |viewer, id, _, cx| {
    viewer.images.reread(id);
    viewer.code.refresh(id);
    viewer.changes.refresh(id);
    viewer.web.retry_tile(id);
    if let Some(object) = viewer.scene.as_ref().and_then(|scene| scene.objects.iter().find(|object| object.id == id)) {
        viewer.browsers.retry_tile(object);
    }
    viewer.terminals.retry(id);
    viewer.graphs.calls.again(id);
    cx.notify();
});

/// Has this app draw a page that another machine draws.
pub(super) const DRAW_HERE: Help = ("Draw Here", |viewer, id, window, cx| viewer.draw_here(id, window, cx));

const RESTART: Help = ("Restart", |viewer, id, _, cx| viewer.revive_terminal(id, cx));

/// A reason that others give in the middle of a line, as a line of its own.
pub(super) fn sentence(reason: &str) -> String {
    let mut chars = reason.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

impl Notice {
    /// There is nothing to show, and nothing wrong with that.
    pub(super) fn empty(says: impl Into<SharedString>) -> Self {
        Self { says: says.into(), about: None, broken: false, help: None, also: None, over: false }
    }

    pub(super) fn broken(says: impl Into<SharedString>) -> Self {
        Self { broken: true, ..Self::empty(says) }
    }

    pub(super) fn about(self, what: Option<impl Into<SharedString>>) -> Self {
        Self { about: what.map(Into::into), ..self }
    }

    pub(super) fn retry(self) -> Self {
        Self { help: Some(RETRY), ..self }
    }

    pub(super) fn also(self, also: Option<Help>) -> Self {
        Self { also, ..self }
    }

    pub(super) fn over(self, over: bool) -> Self {
        Self { over, ..self }
    }

    /// How high the line is that it has over the top of what the tile holds.
    pub(super) fn strip(&self, zoom: f64, chrome: ChromeTextSize) -> f64 {
        if self.over { f64::from(f32::from(chrome.px(STRIP * zoom as f32))) } else { 0. }
    }

    /// The notice of `object`, whose tile is at `frame` and drawn at `zoom`.
    pub(super) fn draw(self, object: &BoardObject, frame: Frame, zoom: f64, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Drawn {
        let scale = zoom as f32;
        let over = self.strip(zoom, chrome);
        let px = |length: f32| chrome.px(length * scale);
        let mut body = if object.kind == Kind::Browser { browser_tiles::local_body(frame, zoom) } else { image_body(frame, zoom) };
        // What the agent did before stays over what it does now.
        let strip = if object.follow_history_present() { FOLLOW_STRIP * zoom } else { 0. };
        (body.y, body.h) = (body.y + strip, body.h - strip);
        let line = |size: f32, color: u32| div().min_w_0().max_w_full().truncate().text_size(px(size)).text_color(rgb(color));
        let room = body.h / f64::from(f32::from(px(1.)));
        let says = line(13., if self.broken { INK } else { MUTED }).when(self.broken, |says| says.font_weight(FontWeight::MEDIUM));
        let words = ZoomText::new(self.says, scale);
        let says = if self.over || room < LINES {
            says.child(words)
        } else {
            says.whitespace_normal().text_center().line_height(relative(1.3)).child(words.rows(if room >= MORE { 3 } else { 2 }))
        };
        let about = self.about.map(|about| line(12., MUTED).text_ellipsis_start().child(ZoomText::new(short_line(&about), scale)));
        let help: Vec<_> = self.help.into_iter().chain(self.also).map(|help| button(object, help, scale, chrome, cx)).collect();
        let place = div().absolute().left(pixels(body.x)).top(pixels(body.y)).w(pixels(body.w)).h(pixels(body.h.max(0.))).overflow_hidden();
        let element = if self.over {
            place.bg(tint(TILE, 0x90)).rounded_b(body_corner(zoom)).child(
                div().h(px(STRIP)).px(px(10.)).flex().items_center().gap(px(8.))
                    .bg(rgb(HEADER)).border_b_1().border_color(rgb(HAIRLINE))
                    .child(says).child(div().flex_1().min_w_0().flex().children(about)).children(help),
            )
        } else {
            place.flex().flex_col().items_center().justify_center().px(px(12.)).gap(px(4.))
                .child(says)
                .children(about.filter(|_| room >= ABOUT))
                .when(room >= HELP && !help.is_empty(), |place| {
                    place.child(div().flex_none().pt(px(6.)).flex().gap(px(8.)).children(help))
                })
        };
        Drawn { element, over: self.over || strip > 0., strip: over, broken: self.broken }
    }
}

/// A notice as it shows on its tile.
pub(super) struct Drawn {
    pub(super) element: Div,
    /// It is over what the tile holds, and not in place of that.
    pub(super) over: bool,
    /// How high the line is that it has over the top of that.
    pub(super) strip: f64,
    pub(super) broken: bool,
}

fn button(
    object: &BoardObject, (label, act): Help, scale: f32, chrome: ChromeTextSize, cx: &Context<Viewer>,
) -> Stateful<Div> {
    let px = |length: f32| chrome.px(length * scale);
    let id = object.id.clone();
    div().id(SharedString::from(format!("help:{id}:{label}"))).flex_none().h(px(22.)).px(px(10.)).flex().items_center()
        .rounded(control() * scale).bg(rgb(RAISED)).text_size(px(12.)).text_color(rgb(INK)).cursor_pointer()
        .hover(|button| button.bg(rgb(HIGHLIGHT))).active(|button| button.opacity(0.7))
        .child(ZoomText::new(label, scale))
        .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
            if viewer.content_hit(&id, event.position, window) {
                cx.stop_propagation();
                act(viewer, &id, window, cx);
            }
        }))
}

impl Viewer {
    /// What the tile of `object` says in place of what it holds, if it cannot show that or it is nothing.
    pub(super) fn tile_notice(&self, object: &BoardObject, terminal: Option<&terminal_view::Card<'_>>) -> Option<Notice> {
        let texts = &self.edits.texts;
        if object.kind == Kind::Note && (texts.typing(&object.id).is_some() || texts.draft(&object.id).is_some()) {
            return None;
        }
        if let Some(problem) = object.problem() {
            return Some(Notice::empty(match problem {
                Problem::NoMarkdown | Problem::EmptyMarkdown => "Empty note",
                Problem::NoImagePath => "No image",
                Problem::NoVideoPath => "No video",
                Problem::NoCodePath => "No file",
                Problem::NoHtml => "Empty page",
            }));
        }
        match object.kind {
            Kind::Image => self.images.notice(object),
            Kind::Html | Kind::Video => self.web.notice(object),
            Kind::Code => self.code.notice(object),
            Kind::Changes => self.changes.notice(&object.id),
            Kind::Note => object.preview().is_none_or(|text| text.trim().is_empty()).then(|| Notice::empty("Empty note")),
            Kind::Browser => self.browser_trouble(object),
            Kind::Diagram => match object.calls() {
                Some(calls) => self.graphs.calls.notice(&object.id, calls),
                None => Some(Notice::broken("Graph cannot be drawn").about(Some(object.knowledge()?.err()?.to_owned()))),
            },
            Kind::Terminal => {
                let card = terminal?;
                let notice = match card.reason()? {
                    _ if card.ended() => Notice { help: Some(RESTART), ..Notice::empty("Terminal ended") },
                    reason => Notice::broken(reason.to_owned()).retry(),
                };
                Some(notice.over(card.stale()))
            }
            _ => None,
        }
    }

    /// What the tile of `object` at `frame`, whose image is `art`, says while what it holds is on its way.
    pub(super) fn tile_progress(&self, object: &BoardObject, art: &Art, frame: Frame, zoom: f64) -> Option<SharedString> {
        let waits = match object.kind {
            Kind::Image => matches!(art, Art::Static),
            Kind::Html | Kind::Video => matches!(art, Art::Local(None, _)) || matches!(art, Art::Static) && self.web.draws(),
            Kind::Browser => self.browsers.page(object).is_none_or(|page| page.loading),
            Kind::Code => self.code.waits(object) && code_tiles::Layout::new(object, frame, zoom).is_some(),
            Kind::Changes => self.changes.waits(&object.id) && changes_tiles::Layout::new(object, frame, zoom).is_some(),
            Kind::Terminal if self.terminals.card(&object.id)?.connecting() => return Some("Connecting…".into()),
            Kind::Note => object.listed_start(),
            Kind::Diagram => return object.calls().filter(|calls| calls.graph.is_none()).map(|calls| match calls.spec.aim.direction {
                Direction::Incoming => "Finding callers…".into(),
                Direction::Outgoing | Direction::Both => "Finding calls…".into(),
            }),
            _ => false,
        };
        waits.then(|| self.web.progress(object).unwrap_or("Loading…".into()))
    }
}

/// In the `body` of the tile of `object`, what `says` how it loads, after a moment.
pub(super) fn progress(object: &BoardObject, says: SharedString, body: Frame, zoom: f64, chrome: ChromeTextSize) -> AnyElement {
    let scale = zoom as f32;
    div().absolute().left(pixels(body.x)).top(pixels(body.y)).w(pixels(body.w)).h(pixels(body.h)).overflow_hidden()
        .flex().items_center().justify_center()
        .text_size(chrome.px(13. * scale)).text_color(rgb(MUTED)).child(ZoomText::new(says, scale))
        .with_animation(SharedString::from(format!("loads:{}", object.id)), Animation::new(PATIENCE), |text, part| {
            text.opacity(if part < 1. { 0. } else { 1. })
        })
        .into_any_element()
}
