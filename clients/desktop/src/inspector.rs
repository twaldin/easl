//! The inspector: a read-only sheet over the board with all of one object's title, what it is,
//! and its text, which a tile on the board cuts to the rows it has room for, or hides when zoomed
//! out. It writes nothing: an open ask's answer goes through the Needs-you drawer.

use super::{Action, ChromeTextSize, Viewer, ask_index, chrome_heading, modal, short_line, shortcut};
use crate::answering::byte_size;
use crate::clipboard;
use crate::settings;
use crate::palette::{HAIRLINE, INK, MUTED, PANEL, RAISED, STALE, rgb};
use easl_desktop::{AskOption, BoardObject, BodyFont, Frame, Scene};
use gpui::{
    Context, Div, Keystroke, MouseButton, MouseDownEvent, ScrollHandle, SharedString, Window, div,
    point, prelude::*, px, };
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

/// The most of all that the sheet shows of an object, in bytes, that it reads and lays out: a
/// title too long for its heading, the text, a group's members or an ask's options, and a
/// question's state under them. That is all of a live note, which the host lists to its first 400
/// characters, and pages of anything longer.
const SHOWN_BYTES: usize = 32 * 1024;
/// The most that Copy puts on the clipboard, in bytes: of the text, a group's members, and an
/// ask's options, all told. The viewer's own hold on the X11 clipboard hands the text over in one
/// request, without INCR, and an X server takes at most 16 MiB in one, with BIG-REQUESTS: the
/// hold refuses more. 4 MiB is well inside that, and quick to copy on the window's thread.
const COPY_BYTES: usize = 4 * 1024 * 1024;
/// The text's line height, and how far ↑ and ↓ scroll it: three of its lines.
const LINE: f32 = 18.;
const STEP: f32 = LINE * 3.;
/// How much of the last page stays in view when a page scrolls.
const OVERLAP: f32 = LINE * 2.;
/// The heading's text size, which no character of a title is taken to be wider than.
const TITLE_SIZE: f32 = 16.;
/// How much narrower the heading's title is than the window: the dialog's 12 px margins and the
/// panel's 13 px insets each side, 8 px of gap, and how to close it.
const PANEL_INSET: f32 = 24. + 26. + 8.;
const TITLE_INSET: f32 = PANEL_INSET + 72.;
const PANEL_WIDTH: f32 = 640.;

/// What the inspector shows of an object, as a snapshot has it.
#[derive(Debug, PartialEq)]
struct Inspected {
    /// What the heading shows of the title, on two lines at most: its first line, up to 200
    /// characters.
    heading: SharedString,
    /// How many characters long the title is, or `usize::MAX` if the heading shows only some of
    /// its lines.
    title_chars: usize,
    /// What it is and where: its kind, ID and revision, its group, its frame, and who asks or
    /// which model runs in it.
    about: Vec<String>,
    font: BodyFont,
    /// The text box in a window too narrow for the heading to show all of the title, which shows
    /// whole above the text.
    above: TextBox,
    /// The text box in a window wide enough for the heading to show all of the title, if one is.
    under: Option<TextBox>,
    /// A question's state, which the text box shows whole under the rest and counts.
    hint: Option<Box<str>>,
    /// What Copy puts on the clipboard, as far as `COPY_BYTES` of it reach: the text as the props
    /// have it, a note's Markdown too, then a group's members or an ask's options as the sheet
    /// shows them; else the title.
    copy: String,
    /// How many bytes all of it holds, if Copy takes only its start.
    copy_whole: Option<usize>,
    /// An ask that waits on the user.
    open_ask: bool,
    /// A long note, of which the host lists only the start.
    listed_start: bool,
}

/// What the text box shows, as far as `SHOWN_BYTES` of all of it reach: the title, where the
/// heading might cut it, then the text, then a question's state.
#[derive(Debug, PartialEq)]
struct TextBox {
    /// The title, as far as `SHOWN_BYTES` reach, if it shows above the text.
    title: Option<SharedString>,
    /// The object's text on its whole lines, then a group's members or an ask's options, a line
    /// each, with each option's case under it, as far as `SHOWN_BYTES` of all of them, the title
    /// and a question's state reach.
    text: SharedString,
    /// How many bytes of all that the box would show the title, `text` and a question's state come
    /// from, and how many it has, if they show only its start.
    cut: Option<(usize, usize)>,
}

impl TextBox {
    /// What the text box shows of `object`: `title` above its text, if given, then `members` and
    /// `options`, then `hint`, a question's state, whole and on a line of its own, which counts
    /// toward what it shows with the line feed before it. It reads and lays out only the start of
    /// all of them: what lies past it costs the window's thread nothing but its length.
    fn of(
        object: &BoardObject,
        title: Option<&str>,
        members: &[&str],
        options: &[AskOption],
        hint: Option<&str>,
    ) -> Self {
        let mut shown = Capped::new(SHOWN_BYTES);
        if let Some(hint) = hint {
            shown.reserve(hint.len() + 1);
        }
        let title = title.map(|title| {
            shown.push(title);
            SharedString::from(shown.split())
        });
        if let (Some(full), Some((body, read))) = (object.full_text(), object.full_body(shown.room))
        {
            // A text of nothing but spaces, tabs and line ends shows none, as a note's would; Copy
            // still takes it as written.
            let lines = if body.lines.iter().all(|line| line.trim().is_empty()) {
                &[][..]
            } else {
                &body.lines[..]
            };
            shown.lines(lines, read, full.len());
        }
        extras(&mut shown, members, options);
        Self {
            title,
            cut: shown.cut().then_some((shown.taken, shown.whole)),
            text: shown.text.into(),
        }
    }
}

/// Text put together from parts, as far as `room` bytes of them reach: the first part that does
/// not fit ends on its last character that does, and no part after it shows. What lies past the
/// room is not copied, only counted.
#[derive(Debug)]
struct Capped {
    text: String,
    room: usize,
    /// How many bytes of the parts it holds, with those it split off, and how many all of them
    /// hold.
    taken: usize,
    whole: usize,
}

impl Capped {
    fn new(room: usize) -> Self {
        Self {
            text: String::new(),
            room,
            taken: 0,
            whole: 0,
        }
    }

    /// Whether it holds only the start of its parts.
    fn cut(&self) -> bool {
        self.taken < self.whole
    }

    /// Counts `bytes` that show whole apart from the parts, toward the room and all that it holds.
    fn reserve(&mut self, bytes: usize) {
        self.room -= bytes;
        self.taken += bytes;
        self.whole += bytes;
    }

    fn push(&mut self, part: &str) {
        let cut = self.cut();
        self.whole += part.len();
        if cut {
            return;
        }
        let end = part.floor_char_boundary(self.room);
        self.text.push_str(&part[..end]);
        self.taken += end;
        self.room = if end < part.len() { 0 } else { self.room - end };
    }

    /// `gap`, before a part that follows another.
    fn gap(&mut self, gap: &str) {
        if !self.text.is_empty() || self.cut() {
            self.push(gap);
        }
    }

    /// `lines`, which show the first `read` bytes of a text of `whole` bytes, and fit in the room
    /// with a line feed between each two.
    fn lines(&mut self, lines: &[Box<str>], read: usize, whole: usize) {
        let start = self.text.len();
        for (index, line) in lines.iter().enumerate() {
            if index > 0 {
                self.text.push('\n');
            }
            self.text.push_str(line);
        }
        self.room -= self.text.len() - start;
        self.taken += read;
        self.whole += whole;
    }

    /// What it holds so far, which shows apart: the parts that follow show in a text of their
    /// own, in the room that is left.
    fn split(&mut self) -> String {
        std::mem::take(&mut self.text)
    }
}

/// After what `text` holds: a group's `members`, then an ask's `options`, a line each, with each
/// option's case under it.
fn extras(text: &mut Capped, members: &[&str], options: &[AskOption]) {
    for member in members {
        text.gap("\n");
        text.push(member);
    }
    for (index, option) in options.iter().enumerate() {
        text.gap(if index == 0 { "\n\n" } else { "\n" });
        text.push(&format!("{}. ", index + 1));
        text.push(&option.label);
        if option.recommended {
            text.push("   ·   Recommended");
        }
        if let Some(why) = &option.why {
            text.push("\n    ");
            text.push(why);
        }
    }
}

/// The most of a kind, an ID, a group's title, an asker, a model, or an expiry that a line of what
/// the object is shows, in bytes: more than the panel's width holds, and quick to lay out however
/// long the props make it.
const NAME_BYTES: usize = 256;

/// The first line of `text` as far as `NAME_BYTES` of it reach, cut on a character, with an
/// ellipsis if that is not all of it. Nothing past them is read.
fn brief(text: &str) -> Cow<'_, str> {
    let start = &text[..text.floor_char_boundary(NAME_BYTES)];
    let line = start.find(['\n', '\r']).map_or(start, |end| &start[..end]);
    if line.len() == text.len() {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(format!("{line}…"))
    }
}

/// How many characters the heading's two lines hold at least, in a window `width` px wide.
fn heading_chars(width: f32) -> usize {
    let line = width.min(PANEL_WIDTH + 24.) - TITLE_INSET;
    (2. * line / TITLE_SIZE).max(0.) as usize
}

impl Inspected {
    fn of(scene: &Scene, object: &BoardObject) -> Self {
        let asked = scene.asked(object);
        let mut about = vec![format!(
            "{}   ·   {}   ·   rev {}",
            brief(object.kind.as_str()),
            brief(&object.id),
            object.rev
        )];
        let mut groups = scene
            .on_board()
            .filter(|group| group.members().contains(&object.id));
        if let Some(group) = groups.next() {
            let mut line = format!("In {}", brief(group.title()));
            // Every group it is a member of, on one row: no more than the row shows.
            for group in groups {
                line.push_str("   ·   ");
                if line.len() > NAME_BYTES {
                    line.push('…');
                    break;
                }
                line.push_str(&brief(group.title()));
            }
            about.push(line);
        }
        let Frame { x, y, w, h } = object.frame;
        about.push(format!("At {x:.0}, {y:.0}   ·   {w:.0} × {h:.0}"));
        if let Some(asked) = asked {
            // Who asked a closed question shows as it does while open; only an open one waits.
            let parts = asked
                .asker
                .map(|asker| format!("Asked by {}", brief(asker)))
                .or_else(|| asked.open.then(|| "Waits on you".into()))
                .into_iter()
                .chain(
                    asked
                        .model
                        .into_iter()
                        .chain(asked.expires_at)
                        .map(|part| brief(part).into_owned()),
                )
                .collect::<Vec<_>>();
            if !parts.is_empty() {
                about.push(parts.join("   ·   "));
            }
        } else if let Some(model) = object.model() {
            about.push(format!("Model {}", brief(model)));
        }
        let title = object.title();
        // The heading's first line of the title, up to 200 characters, lies in its first 800 bytes.
        let heading = short_line(&title[..title.floor_char_boundary(4 * 200)]);
        let title_chars = if heading.len() == title.len() {
            title.chars().count()
        } else {
            usize::MAX
        };
        // A group's members, by title, or by ID once gone, and an ask's options follow the text.
        let members = object.members();
        let titles: HashMap<&str, &str> = if members.is_empty() {
            HashMap::new()
        } else {
            scene
                .on_board()
                .map(|member| (member.id.as_str(), member.title()))
                .collect()
        };
        let members: Vec<&str> = members
            .iter()
            .map(|id| titles.get(id.as_str()).copied().unwrap_or(id))
            .collect();
        let options = asked.map_or(&[][..], |asked| asked.options);
        let full = object.full_text();
        let (font, hint) = match (full, object.body()) {
            (Some(_), Some(body)) => (body.font, body.hint.clone()),
            _ => (BodyFont::Prose, None),
        };
        // The text box counts the title toward what it shows where it shows it, above the text:
        // in a window too narrow for the heading to show all of it, which is every window if the
        // heading cuts it.
        let above = TextBox::of(object, Some(title), &members, options, hint.as_deref());
        let under = (title_chars <= heading_chars(f32::INFINITY))
            .then(|| TextBox::of(object, None, &members, options, hint.as_deref()));
        // Copy takes only the start of what it copies, as the props have it, a note's Markdown
        // too: what lies past it costs the window's thread nothing but its length.
        let mut copy = Capped::new(COPY_BYTES);
        if let Some(full) = full {
            copy.push(full);
        }
        extras(&mut copy, &members, options);
        if copy.whole == 0 {
            copy.push(title);
        }
        Self {
            heading: heading.into(),
            title_chars,
            about,
            font,
            above,
            under,
            hint,
            copy_whole: copy.cut().then_some(copy.whole),
            copy: copy.text,
            open_ask: asked.is_some_and(|asked| asked.open),
            listed_start: object.listed_start(),
        }
    }

    /// The text box in a window `width` px wide: it shows the title above the text where the
    /// heading's two lines might not hold all of it, and counts it toward what it shows there.
    fn text_box(&self, width: f32) -> &TextBox {
        match &self.under {
            Some(under) if self.title_chars <= heading_chars(width) => under,
            _ => &self.above,
        }
    }

    /// What the sheet says, in a window `width` px wide, of a text that it shows or copies only the
    /// start of.
    fn notice(&self, width: f32) -> Option<String> {
        let copies = match self.copy_whole {
            None => "C copies all of it.".to_owned(),
            Some(whole) => format!(
                "C copies only the first {}.",
                part_of(self.copy.len(), whole)
            ),
        };
        match self.text_box(width).cut {
            Some((read, whole)) => Some(format!(
                "Shows the first {}. {copies}",
                part_of(read, whole)
            )),
            None => self.copy_whole.is_some().then_some(copies),
        }
    }

    /// What the sheet says once Copy has put the text on the clipboard.
    fn copied_label(&self) -> String {
        match self.copy_whole {
            None => "Copied".into(),
            Some(whole) => format!("Copied the first {}", part_of(self.copy.len(), whole)),
        }
    }
}

/// `part` bytes of `whole`, as the sheet says them: in bytes, grouped by thousands, where the
/// sizes they round to would read the same.
fn part_of(part: usize, whole: usize) -> String {
    let (shown, of) = (byte_size(part), byte_size(whole));
    if shown != of {
        return format!("{shown} of {of}");
    }
    let grouped = |bytes: usize| {
        let digits = bytes.to_string();
        let mut grouped = String::with_capacity(digits.len() * 4 / 3);
        for (index, digit) in digits.chars().enumerate() {
            if index > 0 && (digits.len() - index).is_multiple_of(3) {
                grouped.push(',');
            }
            grouped.push(digit);
        }
        grouped
    };
    format!("{} of {} bytes", grouped(part), grouped(whole))
}

pub(super) enum Inspection {
    Object(Box<Inspector>),
    Selection,
}

impl Inspection {
    pub fn refresh(&mut self, scene: &Scene) -> bool {
        match self {
            Self::Object(inspector) => inspector.refresh(scene),
            Self::Selection => true,
        }
    }

    pub(super) fn render(&self, count: usize, can_answer: bool, width: f32, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        match self {
            Self::Object(inspector) => inspector.render(can_answer, width, chrome, cx),
            Self::Selection => {
                let panel = div().max_w(px(PANEL_WIDTH)).child(chrome_heading(
                    div()
                        .flex_1()
                        .text_size(chrome.px(TITLE_SIZE))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(format!("{count} selected")),
                    "Esc to close",
                    chrome,
                ));
                modal(panel, 40., cx, |viewer| viewer.inspector = None)
            }
        }
    }
}

/// How far Copy has got with the text shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Copied {
    /// Not asked for since the text shown last changed.
    Not,
    /// On its way to the clipboard: the number of the Copy that asked for it.
    Asked(u64),
    /// The clipboard took it.
    Took,
    /// The clipboard did not take it.
    Refused,
}

/// The number of the last Copy asked for, in any inspector: a Copy hears of its own text alone.
static COPIES: AtomicU64 = AtomicU64::new(0);

pub(super) struct Inspector {
    board: String,
    id: String,
    shown: Inspected,
    /// The latest snapshot no longer has the object: it shows as it last was.
    gone: bool,
    copied: Copied,
    scroll: ScrollHandle,
}

impl Inspector {
    pub(super) fn new(scene: &Scene, object: &BoardObject) -> Self {
        Self {
            board: scene.board.clone(),
            id: object.id.clone(),
            shown: Inspected::of(scene, object),
            gone: false,
            copied: Copied::Not,
            scroll: ScrollHandle::new(),
        }
    }

    /// A Copy of the text shown is on its way to the clipboard: its number, which it hears with.
    fn copy(&mut self) -> u64 {
        let asked = COPIES.fetch_add(1, Ordering::Relaxed) + 1;
        self.copied = Copied::Asked(asked);
        asked
    }

    /// The Copy `asked` heard whether the clipboard `took` its text: the sheet says so, unless the
    /// text shown changed, or another Copy came, since it was asked for. Whether that changed what
    /// the sheet says.
    fn heard(&mut self, asked: u64, took: bool) -> bool {
        if self.copied != Copied::Asked(asked) {
            return false;
        }
        self.copied = if took { Copied::Took } else { Copied::Refused };
        true
    }

    /// A new snapshot of the board: the object as it has it, drawn or not, or as it last was if the
    /// board no longer has it. False for a snapshot of another board, which the inspector has
    /// nothing to show of.
    pub(super) fn refresh(&mut self, scene: &Scene) -> bool {
        if scene.board != self.board {
            return false;
        }
        match scene.object(&self.id) {
            Some(object) => {
                let shown = Inspected::of(scene, object);
                if shown != self.shown {
                    self.shown = shown;
                    self.copied = Copied::Not;
                }
                self.gone = false;
            }
            None => self.gone = true,
        }
        true
    }

    /// Scrolls the text `delta` px further down, within its ends.
    fn scroll_by(&self, delta: f32) {
        let offset = self.scroll.offset();
        let end = f32::from(self.scroll.max_offset().y);
        let y = (f32::from(offset.y) - delta).clamp(-end, 0.);
        self.scroll.set_offset(point(offset.x, px(y)));
    }

    fn page(&self) -> f32 {
        (f32::from(self.scroll.bounds().size.height) - OVERLAP).max(STEP)
    }

    /// The sheet, in a window `width` px wide.
    pub(super) fn render(&self, can_answer: bool, width: f32, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let width = PANEL_INSET
            + (width.min(PANEL_WIDTH + 24.) - PANEL_INSET) * 100. / f32::from(chrome.percent());
        let shown = &self.shown;
        let line = |text: String, color: u32| {
            div()
                .flex_none()
                .truncate()
                .text_size(chrome.px(12.))
                .text_color(rgb(color))
                .child(text)
        };
        let mut notices = Vec::new();
        if self.gone {
            notices.push(line(
                "Deleted from the board: this is how it last was.".into(),
                STALE,
            ));
        }
        if shown.listed_start {
            notices.push(line(
                "The host lists only the first 400 characters of a long note.".into(),
                MUTED,
            ));
        }
        if let Some(notice) = shown.notice(width) {
            notices.push(line(notice, MUTED));
        }
        // The heading shows two lines of the title at most, so that the text and Copy stay in
        // view; the text box shows all of a title that it might cut, as it counted it.
        let text_box = shown.text_box(width);
        let whole_title = text_box.title.clone().map(|title| {
            div()
                .pb_2()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(title)
        });
        let text = if text_box.text.is_empty() {
            div().text_color(rgb(MUTED)).child("No text")
        } else {
            div()
                .when(shown.font == BodyFont::Mono, |text| {
                    text.font_family(settings::mono()).text_size(chrome.px(12.))
                })
                .child(text_box.text.clone())
        };
        let button = |label: &'static str, key: &'static str| {
            div()
                .flex_none()
                .flex()
                .gap_2()
                .px_2()
                .py_1()
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(HAIRLINE))
                .bg(rgb(RAISED))
                .cursor_pointer()
                .child(label)
                .child(div().text_color(rgb(MUTED)).child(key))
        };
        let answer = (shown.open_ask && !self.gone).then(|| {
            button(
                if can_answer {
                    "Answer in Needs you"
                } else {
                    "Show in Needs you"
                },
                "A",
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count == 1 {
                        viewer.answer_inspected(window);
                        viewer.overlay_click = viewer.inspector.is_none();
                        cx.notify();
                    }
                }),
            )
        });
        let panel = div()
            .max_w(px(PANEL_WIDTH))
            .child(chrome_heading(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(chrome.px(TITLE_SIZE))
                    .line_clamp(2)
                    .text_ellipsis()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(shown.heading.clone()),
                "Esc to close",
                chrome,
            ))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .children(shown.about.iter().map(|about| line(about.clone(), MUTED))),
            )
            .children(notices)
            .child(
                div()
                    .id("inspected")
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(HAIRLINE))
                    .bg(rgb(PANEL))
                    .text_size(chrome.px(13.))
                    .line_height(chrome.px(LINE))
                    .text_color(rgb(INK))
                    .children(whole_title)
                    .child(text)
                    .children(shown.hint.as_deref().map(|hint| {
                        div()
                            .pt_2()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(rgb(MUTED))
                            .child(hint.to_owned())
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .text_size(chrome.px(12.))
                    .child(button("Copy", "C").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|viewer, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if event.click_count == 1 {
                                viewer.copy_inspected(cx);
                                cx.notify();
                            }
                        }),
                    ))
                    .children(answer)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_right()
                            .text_size(chrome.px(11.))
                            .text_color(rgb(MUTED))
                            .child(match self.copied {
                                Copied::Not => SharedString::from("↑/↓ or Page Up/Down: Scroll"),
                                Copied::Asked(_) => SharedString::from("Copying…"),
                                Copied::Took => SharedString::from(shown.copied_label()),
                                Copied::Refused => {
                                    SharedString::from("Not copied: the clipboard did not take it")
                                }
                            }),
                    ),
            );
        modal(panel, 40., cx, |viewer| viewer.inspector = None)
    }
}

impl Viewer {
    pub(super) fn inspect_selection(&mut self) {
        if let Some(id) = self.selection.single().map(str::to_owned) {
            self.inspect(&id);
        } else if self.selection.len() > 1 {
            self.open_inspector(Inspection::Selection);
        }
    }

    /// Opens the inspector on `id`, an object on the board shown, drawn or not.
    pub(super) fn inspect(&mut self, id: &str) {
        let Some(scene) = &self.scene else {
            return;
        };
        let Some(object) = scene.object(id) else {
            return;
        };
        self.open_inspector(Inspection::Object(Box::new(Inspector::new(scene, object))));
    }

    fn open_inspector(&mut self, inspector: Inspection) {
        self.inspector = Some(inspector);
        // A double click can reach a tile from the composer. It releases the keys but sends nothing.
        self.answering.release();
        self.space_down = false;
        self.drag = None;
        self.zoom_scroll = 0.;
        self.overlay_click = false;
    }

    pub(super) fn inspector_key(
        &mut self,
        stroke: &Keystroke,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The switcher opens over the inspector, which closes once the board switches.
        if shortcut(stroke) == Some("b") || self.app_shortcut(stroke) == Some(Action::OpenBoard) {
            if !held {
                self.open_switcher(window, cx);
            }
            return;
        }
        let Some(key) = shortcut(stroke) else {
            return;
        };
        match key {
            "escape" => self.inspector = None,
            "i" if !held => self.inspector = None,
            "q" => window.remove_window(),
            _ => {
                let Some(Inspection::Object(inspector)) = &self.inspector else {
                    return;
                };
                match key {
                    "up" | "k" => inspector.scroll_by(-STEP),
                    "down" | "j" => inspector.scroll_by(STEP),
                    "pageup" => inspector.scroll_by(-inspector.page()),
                    "pagedown" | "space" => inspector.scroll_by(inspector.page()),
                    "home" => inspector.scroll_by(f32::NEG_INFINITY),
                    "end" => inspector.scroll_by(f32::INFINITY),
                    "c" if !held => self.copy_inspected(cx),
                    "a" if !held => self.answer_inspected(window),
                    _ => return,
                }
            }
        }
        cx.notify();
    }

    /// Puts what Copy takes of the inspected object on the clipboard, at most `COPY_BYTES`, off
    /// the window's thread: the sheet says Copied only once the clipboard took it.
    fn copy_inspected(&mut self, cx: &mut Context<Self>) {
        let Some(Inspection::Object(inspector)) = &mut self.inspector else {
            return;
        };
        let written = clipboard::write(cx, inspector.shown.copy.clone());
        let asked = inspector.copy();
        cx.spawn(async move |this, cx| {
            let took = written.await;
            let _ = this.update(cx, |viewer, cx| {
                if let Some(Inspection::Object(inspector)) = &mut viewer.inspector
                    && inspector.heard(asked, took)
                {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Takes the inspected ask to the Needs-you drawer, highlighted and selected, and starts an
    /// answer to it there, as `A` does in the drawer. That sends nothing.
    fn answer_inspected(&mut self, window: &Window) {
        let Some(id) = self
            .inspector
            .as_ref()
            .and_then(|inspector| match inspector {
                Inspection::Object(object) if object.shown.open_ask && !object.gone => {
                    Some(object.id.clone())
                }
                _ => None,
            })
        else {
            return;
        };
        let Some(index) = ask_index(self.open_asks(), Some(&id)) else {
            return;
        };
        self.inspector = None;
        self.selection.select(&id);
        if !self.drawer {
            self.set_drawer(true);
        }
        self.activate_ask(index, self.viewport(window));
        self.begin_answer();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn board(board: &str, objects: Vec<Value>) -> Scene {
        let snapshot =
            json!({"board": board, "root": "/fixture", "revision": 1, "objects": objects});
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    fn object(id: &str, kind: &str, rev: u64, props: Value) -> Value {
        json!({
            "id": id, "type": kind, "rev": rev, "z": 1,
            "frame": {"x": 40, "y": 60, "w": 300, "h": 200},
            "props": props,
        })
    }

    fn note(rev: u64, markdown: &str) -> Value {
        object(
            "obj_note",
            "note",
            rev,
            json!({"title": "Checklist", "markdown": markdown}),
        )
    }

    fn train(objects: Vec<Value>) -> Scene {
        let group = json!({
            "id": "obj_train", "type": "group", "rev": 1, "z": 0,
            "frame": {"x": 0, "y": 0, "w": 900, "h": 600},
            "props": {"title": "Release train", "members": ["obj_note", "obj_ask", "obj_gone"]},
        });
        board("brd_one", [group].into_iter().chain(objects).collect())
    }

    fn inspector(scene: &Scene, id: &str) -> Inspector {
        Inspector::new(scene, scene.object(id).unwrap())
    }

    /// A window wide enough for the heading to hold a title of 66 characters.
    const WIDE: f32 = 960.;

    impl Inspected {
        /// What the text box shows in a `WIDE` window.
        fn wide(&self) -> &TextBox {
            self.text_box(WIDE)
        }
    }

    #[test]
    fn shows_every_line_and_what_the_object_is() {
        let markdown = (1..=48)
            .map(|n| format!("step {n:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let source = format!("# Deploy\n```\n\tcargo build\n```\n{markdown}");
        let scene = train(vec![note(3, &source)]);
        let shown = inspector(&scene, "obj_note").shown;
        assert_eq!(
            (shown.heading.as_ref(), shown.wide().title.as_deref()),
            ("Checklist", None)
        );
        assert_eq!(
            shown.about,
            [
                "note   ·   obj_note   ·   rev 3",
                "In Release train",
                "At 40, 60   ·   300 × 200"
            ]
        );
        assert_eq!(shown.font, BodyFont::Prose);
        // The heading's mark and the fences go, as on the tile; the code keeps its tab.
        assert_eq!(
            shown.wide().text,
            format!("Deploy\n\tcargo build\n{markdown}")
        );
        assert_eq!(shown.copy, source);
        assert!(!shown.open_ask && !shown.listed_start);
        // A group lists its members by title, and the ID of one that is gone.
        let group = inspector(&scene, "obj_train").shown;
        assert_eq!(group.wide().text, "Checklist\nobj_ask\nobj_gone");
        assert_eq!(group.copy, "Checklist\nobj_ask\nobj_gone");
    }

    #[test]
    fn an_open_ask_lists_its_options_and_who_asks() {
        let scene = train(vec![object(
            "obj_ask",
            "question",
            2,
            json!({
                "question": "Ship it?", "status": "open", "asker": {"name": "Planner", "host": "deckbox"},
                "options": [{"id": "now", "label": "Now", "why": "It is ready"}, {"id": "later", "label": "Later"}],
                "recommended": "now",
            }),
        )]);
        let shown = inspector(&scene, "obj_ask").shown;
        assert!(shown.open_ask);
        assert_eq!(shown.about[3], "Asked by Planner@deckbox");
        assert_eq!(
            shown.wide().text,
            "Ship it?\n\n1. Now   ·   Recommended\n    It is ready\n2. Later"
        );
        assert_eq!(
            shown.hint.as_deref(),
            Some("Open · 2 options · recommends Now")
        );
        assert_eq!(shown.copy, shown.wide().text.as_ref());
    }

    #[test]
    fn follows_its_object_through_snapshots_and_shows_it_as_it_was_once_deleted() {
        let mut inspector = inspector(&train(vec![note(1, "first")]), "obj_note");
        inspector.copied = Copied::Took;
        // A snapshot that leaves it as it was keeps Copied.
        assert!(inspector.refresh(&train(vec![note(1, "first")])));
        assert_eq!(inspector.copied, Copied::Took);
        assert!(inspector.refresh(&train(vec![note(2, "second")])));
        assert_eq!(
            (
                inspector.shown.wide().text.as_ref(),
                inspector.gone,
                inspector.copied
            ),
            ("second", false, Copied::Not)
        );
        assert!(inspector.refresh(&train(vec![])));
        assert!(inspector.gone);
        assert_eq!(inspector.shown.wide().text, "second");
        assert!(inspector.refresh(&train(vec![note(3, "back")])));
        assert_eq!(
            (inspector.shown.wide().text.as_ref(), inspector.gone),
            ("back", false)
        );
        // Another board's snapshot, even with an object of the same ID, closes it.
        assert!(!inspector.refresh(&board("brd_two", vec![note(3, "back")])));
    }

    /// The sheet says Copied only once the clipboard took the text, says so when it did not, and
    /// hears nothing of a Copy that another Copy, or new text, came after.
    #[test]
    fn says_copied_only_once_the_clipboard_took_the_text_and_of_the_last_copy_alone() {
        let mut inspector = inspector(&train(vec![note(1, "first")]), "obj_note");
        let refused = inspector.copy();
        assert!(inspector.heard(refused, false));
        assert_eq!(inspector.copied, Copied::Refused);
        let earlier = inspector.copy();
        let later = inspector.copy();
        assert!(!inspector.heard(earlier, true));
        assert_eq!(inspector.copied, Copied::Asked(later));
        assert!(inspector.heard(later, true));
        assert_eq!(inspector.copied, Copied::Took);
        let stale = inspector.copy();
        assert!(inspector.refresh(&train(vec![note(2, "second")])));
        assert!(!inspector.heard(stale, true));
        assert_eq!(inspector.copied, Copied::Not);
    }

    #[test]
    fn follows_an_object_with_nothing_to_draw_as_still_on_the_board() {
        // As the review found it: an open ask resized to no width stays on the board, at a new
        // revision, which the sheet took for deleted, and `i` could not open again.
        let ask = |rev: u64, w: u32| {
            json!({
                "id": "obj_ask", "type": "question", "rev": rev, "z": 1,
                "frame": {"x": 40, "y": 60, "w": w, "h": 200},
                "props": {"question": "Ship it?", "status": "open"},
            })
        };
        let mut sheet = inspector(&train(vec![ask(1, 300)]), "obj_ask");
        let resized = train(vec![ask(2, 0)]);
        assert!(resized.objects.iter().all(|object| object.id != "obj_ask"));
        assert!(sheet.refresh(&resized));
        assert!(!sheet.gone && sheet.shown.open_ask);
        assert_eq!(
            sheet.shown.about,
            [
                "question   ·   obj_ask   ·   rev 2",
                "In Release train",
                "At 40, 60   ·   0 × 200",
                "Waits on you",
            ]
        );
        // It opens again as it is: `Viewer::inspect` finds it on the board too.
        assert_eq!(inspector(&resized, "obj_ask").shown, sheet.shown);
        // Its group lists it by its title, not by its ID as if it were gone.
        assert_eq!(
            inspector(&resized, "obj_train").shown.wide().text,
            "obj_note\nquestion\nobj_gone"
        );
        // Only a snapshot without it says it is deleted.
        assert!(sheet.refresh(&train(vec![])));
        assert!(sheet.gone);
    }

    #[test]
    fn counts_the_title_toward_what_it_shows_in_a_window_of_any_width() {
        // As the review found it: in a window 360 px wide, a title of 48 bytes showed above all of
        // a note of 32 KiB, 32,816 bytes in all, as the sheet counted the title only where the
        // heading cuts it in a window of every width.
        let title = "Forty-eight bytes of title, too long when narrow";
        let lines = "x\n".repeat((SHOWN_BYTES - 64) / 2);
        let markdown = format!("{lines}{}", "M".repeat(64));
        assert_eq!((title.len(), markdown.len()), (48, SHOWN_BYTES));
        let scene = train(vec![object(
            "obj_note",
            "note",
            1,
            json!({"title": title, "markdown": markdown}),
        )]);
        let shown = inspector(&scene, "obj_note").shown;
        let narrow = 360.;
        assert!(heading_chars(narrow) < title.len() && title.len() <= heading_chars(WIDE));
        // Wide, the heading holds the title, and the text box shows all of the note.
        let wide = shown.wide();
        assert_eq!(
            (wide.title.as_deref(), wide.text.as_ref(), wide.cut),
            (None, markdown.as_str(), None)
        );
        assert_eq!(shown.notice(WIDE), None);
        // Narrow, it shows the title above the text, and counts it: the note's last line goes.
        let above = shown.text_box(narrow);
        assert_eq!(
            (above.title.as_deref(), above.text.as_ref()),
            (Some(title), lines.trim_end())
        );
        assert_eq!(
            above.cut,
            Some((title.len() + lines.len() - 1, title.len() + markdown.len()))
        );
        assert_eq!(
            shown.notice(narrow).unwrap(),
            "Shows the first 32,751 of 32,816 bytes. C copies all of it."
        );
        // The window narrows and widens across where the heading holds the title: the text box
        // shows the title where it counts it, and at most SHOWN_BYTES in all.
        for width in [narrow, WIDE, narrow]
            .into_iter()
            .chain((0..=1400).map(|w| w as f32))
        {
            let text_box = shown.text_box(width);
            let title_bytes = text_box.title.as_ref().map_or(0, |title| title.len());
            assert!(title_bytes + text_box.text.len() <= SHOWN_BYTES, "{width}");
            assert_eq!(
                text_box.title.is_some(),
                title.len() > heading_chars(width),
                "{width}"
            );
        }
    }

    #[test]
    fn lays_out_whole_lines_of_a_long_text_and_copies_all_of_it() {
        let markdown = (0..4000)
            .map(|n| format!("line {n:04} of a long note"))
            .collect::<Vec<_>>()
            .join("\n");
        let long = inspector(&train(vec![note(1, &markdown)]), "obj_note").shown;
        assert!(long.wide().text.len() <= SHOWN_BYTES && long.wide().text.len() > SHOWN_BYTES - 32);
        assert!(markdown.starts_with(&format!("{}\n", long.wide().text)));
        assert_eq!(
            long.wide().cut,
            Some((long.wide().text.len(), markdown.len()))
        );
        assert_eq!(
            (long.copy.as_str(), long.copy_whole),
            (markdown.as_str(), None)
        );
        assert_eq!(
            long.notice(WIDE).unwrap(),
            format!(
                "Shows the first {} of {}. C copies all of it.",
                byte_size(long.wide().text.len()),
                byte_size(markdown.len())
            )
        );
        assert_eq!(long.copied_label(), "Copied");
    }

    #[test]
    fn reads_only_the_start_of_a_huge_text_and_says_copy_takes_only_its_start() {
        // A saved reply's note of 25 MiB: the sheet reads 32 KiB of it, and Copy takes what the
        // X11 clipboard can hand over, and says so.
        let line = "a line of a saved reply, of which there are many\n";
        let markdown = line.repeat(25 * 1024 * 1024 / line.len());
        let scene = train(vec![note(1, &markdown)]);
        let started = std::time::Instant::now();
        let huge = inspector(&scene, "obj_note").shown;
        let spent = started.elapsed();
        assert!(spent < std::time::Duration::from_millis(250), "{spent:?}");
        assert!(
            huge.wide().text.len() <= SHOWN_BYTES
                && markdown.starts_with(huge.wide().text.as_ref())
        );
        assert_eq!(
            huge.wide().cut,
            Some((huge.wide().text.len(), markdown.len()))
        );
        assert_eq!(
            (huge.copy.as_str(), huge.copy_whole),
            (&markdown[..COPY_BYTES], Some(markdown.len()))
        );
        assert_eq!(
            huge.notice(WIDE).unwrap(),
            "Shows the first 32 KiB of 25.0 MiB. C copies only the first 4.0 MiB of 25.0 MiB."
        );
        assert_eq!(huge.copied_label(), "Copied the first 4.0 MiB of 25.0 MiB");
        // Copy ends on a character, and no part after it shows.
        let mut copy = Capped::new(COPY_BYTES);
        for part in ["a", &"é".repeat(COPY_BYTES), "b"] {
            copy.push(part);
        }
        assert_eq!(
            (copy.text.len(), copy.taken, copy.whole, copy.cut()),
            (COPY_BYTES - 1, COPY_BYTES - 1, 2 + 2 * COPY_BYTES, true)
        );
    }

    #[test]
    fn says_in_bytes_what_would_round_to_the_same_size() {
        // A note of 33,000 bytes, a little past what the sheet lays out: "32 KiB of 32 KiB" would
        // not say that it shows only the start.
        let markdown = format!("{}\n", "x".repeat(99)).repeat(330);
        let shown = inspector(&train(vec![note(1, &markdown)]), "obj_note").shown;
        assert_eq!(
            shown.notice(WIDE).unwrap(),
            "Shows the first 32,699 of 33,000 bytes. C copies all of it."
        );
        assert_eq!(
            part_of(COPY_BYTES - 1, COPY_BYTES + 2055),
            "4,194,303 of 4,196,359 bytes"
        );
        assert_eq!(part_of(999, 1000), "999 B of 1000 B");
    }

    fn ask(options: Value) -> Scene {
        train(vec![object(
            "obj_ask",
            "question",
            2,
            json!({"question": "Ship it?", "status": "open", "options": options, "recommended": "now"}),
        )])
    }

    #[test]
    fn an_asks_options_count_toward_what_the_sheet_shows_and_copy_takes() {
        // As the review of the inspector found it: a log of 3,000 lines and 255,010 bytes, an
        // option's case. The sheet lays out 32 KiB of all of it, and says so; Copy takes it all.
        let mut log: String = (0..2999)
            .map(|n| format!("{n:04} {}\n", "x".repeat(79)))
            .collect();
        log.push_str(&format!("2999 {}", "x".repeat(90)));
        assert_eq!((log.len(), log.lines().count()), (255_010, 3000));
        let scene = ask(json!([
            {"id": "now", "label": "Now", "why": log},
            {"id": "later", "label": "Later"},
        ]));
        let shown = inspector(&scene, "obj_ask").shown;
        let whole = format!("Ship it?\n\n1. Now   ·   Recommended\n    {log}\n2. Later");
        // The ask's state shows whole under the rest, on a line of its own, and counts.
        let hint = shown.hint.as_deref().unwrap();
        assert_eq!(hint, "Open · 2 options · recommends Now");
        let room = SHOWN_BYTES - hint.len() - 1;
        assert!(shown.wide().text.len() == room && whole.starts_with(shown.wide().text.as_ref()));
        assert_eq!(
            shown.wide().cut,
            Some((SHOWN_BYTES, whole.len() + hint.len() + 1))
        );
        assert_eq!(
            (shown.copy.as_str(), shown.copy_whole),
            (whole.as_str(), None)
        );
        assert_eq!(
            shown.notice(WIDE).unwrap(),
            "Shows the first 32 KiB of 249 KiB. C copies all of it."
        );
        // A case past what Copy takes, after an odd number of bytes: both end on a character, and
        // the sheet says so.
        let vast = "é".repeat(5 * 1024 * 1024 / 2 + 1);
        let scene = ask(json!([{"id": "now", "label": "Now!", "why": vast}]));
        let shown = inspector(&scene, "obj_ask").shown;
        let whole = format!("Ship it?\n\n1. Now!   ·   Recommended\n    {vast}");
        assert!(whole.starts_with(shown.wide().text.as_ref()) && whole.starts_with(&shown.copy));
        let hint = shown.hint.as_deref().unwrap().len() + 1;
        assert_eq!(
            (shown.wide().text.len(), shown.wide().cut),
            (
                SHOWN_BYTES - hint - 1,
                Some((SHOWN_BYTES - 1, whole.len() + hint))
            )
        );
        assert_eq!(
            (shown.copy.len(), shown.copy_whole),
            (COPY_BYTES - 1, Some(whole.len()))
        );
        assert_eq!(
            shown.notice(WIDE).unwrap(),
            "Shows the first 32 KiB of 5.0 MiB. C copies only the first 4.0 MiB of 5.0 MiB."
        );
        assert_eq!(shown.copied_label(), "Copied the first 4.0 MiB of 5.0 MiB");
    }

    #[test]
    fn an_asks_state_counts_toward_what_the_sheet_shows_in_a_window_of_any_width() {
        // As the review found it: an ask of 32,768 bytes, its question, recommended option and
        // case, under which the sheet showed its state, 38 bytes more, and did not say that it
        // showed only the start.
        let question = "Review the timetable?";
        let head = format!("{question}\n\n1. Saffron   ·   Recommended\n    ");
        let why = "Use the main route. ".repeat(2000)[..SHOWN_BYTES - head.len()].to_owned();
        let whole = format!("{head}{why}");
        assert_eq!(whole.len(), SHOWN_BYTES);
        let scene = train(vec![object(
            "obj_ask",
            "question",
            2,
            json!({
                "question": question, "status": "open", "asker": {"name": "Astra"},
                "options": [{"id": "saffron", "label": "Saffron", "why": why}], "recommended": "saffron",
            }),
        )]);
        let shown = inspector(&scene, "obj_ask").shown;
        let hint = shown.hint.as_deref().unwrap();
        assert_eq!(
            (hint, hint.len()),
            ("Open · 1 option · recommends Saffron", 38)
        );
        // The state, the text and any title above it show at most SHOWN_BYTES in all, with the
        // line between the text and the state, and the sheet says it shows only the start, as the
        // window narrows, widens and narrows again.
        for width in [360., 960., 505., 506., 360.]
            .into_iter()
            .chain((0..=1400).map(|w| w as f32))
        {
            let text_box = shown.text_box(width);
            let title = text_box.title.as_ref().map_or(0, |title| title.len());
            let all = title + text_box.text.len() + 1 + hint.len();
            assert!(all <= SHOWN_BYTES, "{width}: {all}");
            assert!(whole.starts_with(text_box.text.as_ref()), "{width}");
            assert!(
                shown.notice(width).unwrap().starts_with("Shows the first "),
                "{width}"
            );
        }
        assert_eq!(shown.wide().text.len(), SHOWN_BYTES - hint.len() - 1);
        assert_eq!(
            shown.notice(WIDE).unwrap(),
            "Shows the first 32,768 of 32,807 bytes. C copies all of it."
        );
        // Copy takes all of it, whatever the sheet shows.
        assert_eq!(
            (shown.copy.as_str(), shown.copy_whole),
            (whole.as_str(), None)
        );
    }

    #[test]
    fn a_closed_ask_keeps_who_asked_it_and_what_it_offered_but_cannot_be_answered() {
        // As the review found it: once the ask was cancelled and archived, the sheet lost who
        // asked it and its options, and Copy took only its question, though the host still had
        // them.
        let ask = |rev: u64, status: Value| {
            let mut props = json!({
                "question": "Review the timetable?", "asker": {"name": "Astra"},
                "options": [{"id": "saffron", "label": "Saffron", "why": "Use the main route"}],
                "recommended": "saffron",
            });
            props
                .as_object_mut()
                .unwrap()
                .extend(status.as_object().unwrap().clone());
            object("obj_ask", "question", rev, props)
        };
        let whole = "Review the timetable?\n\n1. Saffron   ·   Recommended\n    Use the main route";
        let mut sheet = inspector(&train(vec![ask(1, json!({"status": "open"}))]), "obj_ask");
        assert!(sheet.shown.open_ask);
        assert_eq!(
            (sheet.shown.about[3].as_str(), sheet.shown.copy.as_str()),
            ("Asked by Astra", whole)
        );
        for (rev, status, hint) in [
            (2, json!({"status": "cancelled"}), "Cancelled"),
            (
                3,
                json!({"status": "cancelled", "archived": true}),
                "Cancelled",
            ),
            (
                4,
                json!({"status": "answered", "archived": true}),
                "Answered",
            ),
            (5, json!({"status": "expired"}), "Expired"),
        ] {
            let scene = train(vec![ask(rev, status)]);
            assert!(scene.asks.is_empty());
            assert!(sheet.refresh(&scene));
            let shown = &sheet.shown;
            // Only the answer goes: an ask that no longer waits cannot be answered.
            assert!(!sheet.gone && !shown.open_ask, "{rev}");
            assert_eq!(
                shown.about,
                [
                    format!("question   ·   obj_ask   ·   rev {rev}"),
                    "In Release train".into(),
                    "At 40, 60   ·   300 × 200".into(),
                    "Asked by Astra".into(),
                ]
            );
            assert_eq!(
                (shown.wide().text.as_ref(), shown.copy.as_str()),
                (whole, whole),
                "{rev}"
            );
            assert_eq!(shown.hint.as_deref(), Some(hint));
            // It opens as it is, too.
            assert_eq!(inspector(&scene, "obj_ask").shown, sheet.shown);
        }
        // A closed ask from a terminal takes its name and model from it, as an open one does.
        let scene = train(vec![
            object(
                "obj_builder",
                "terminal",
                1,
                json!({"name": "Builder", "agent": {"model": "opus-ink"}}),
            ),
            object(
                "obj_ask",
                "question",
                2,
                json!({"question": "Ship?", "status": "answered", "asker": {"tile": "obj_builder"}}),
            ),
        ]);
        assert_eq!(
            inspector(&scene, "obj_ask").shown.about[3],
            "Asked by Builder   ·   opus-ink"
        );
    }

    #[test]
    fn names_every_group_an_object_is_in() {
        let group = |id: &str, title: &str| {
            json!({
                "id": id, "type": "group", "rev": 1, "z": 0,
                "frame": {"x": 0, "y": 0, "w": 900, "h": 600},
                "props": {"title": title, "members": ["obj_note"]},
            })
        };
        let scene = board(
            "brd_one",
            vec![
                group("obj_amber", "Amberlane"),
                group("obj_cobalt", "Cobaltlane"),
                note(1, "Mooring"),
            ],
        );
        assert_eq!(
            inspector(&scene, "obj_note").shown.about[1],
            "In Amberlane   ·   Cobaltlane"
        );
    }

    #[test]
    fn a_groups_members_count_toward_what_the_sheet_shows_and_copy_takes() {
        let missing: Vec<String> = (0..3000).map(|n| format!("obj_gone_{n:04}")).collect();
        let members: Vec<&str> = ["obj_note"]
            .into_iter()
            .chain(missing.iter().map(String::as_str))
            .collect();
        let group = json!({
            "id": "obj_crowd", "type": "group", "rev": 1, "z": 0,
            "frame": {"x": 0, "y": 0, "w": 900, "h": 600},
            "props": {"title": "Crowd", "members": members},
        });
        let scene = board("brd_one", vec![group, note(1, "first")]);
        let shown = inspector(&scene, "obj_crowd").shown;
        let whole = format!("Checklist\n{}", missing.join("\n"));
        assert!(
            shown.wide().text.len() == SHOWN_BYTES && whole.starts_with(shown.wide().text.as_ref())
        );
        assert_eq!(shown.wide().cut, Some((SHOWN_BYTES, whole.len())));
        assert_eq!(
            (shown.copy.as_str(), shown.copy_whole),
            (whole.as_str(), None)
        );
        assert_eq!(
            shown.notice(WIDE).unwrap(),
            "Shows the first 32 KiB of 41 KiB. C copies all of it."
        );
    }

    #[test]
    fn a_title_the_heading_cuts_counts_toward_what_the_sheet_shows() {
        let titled = |title: &str| {
            let scene = train(vec![object(
                "obj_note",
                "note",
                1,
                json!({"title": title, "markdown": "Under it"}),
            )]);
            inspector(&scene, "obj_note").shown
        };
        // A title of 43,200 bytes shows its first 32 KiB, and the text none.
        let title = "Long heading word ".repeat(2400);
        let shown = titled(&title);
        let above = shown.wide().title.as_ref().unwrap();
        assert!(above.len() == SHOWN_BYTES && title.starts_with(above.as_ref()));
        assert_eq!(shown.wide().text, "");
        assert_eq!(shown.wide().cut, Some((SHOWN_BYTES, title.len() + 8)));
        assert_eq!((shown.copy.as_str(), shown.copy_whole), ("Under it", None));
        // A title that fits leaves the rest of the room to the text.
        let shown = titled(&title[..6480]);
        assert_eq!(
            (shown.wide().text.as_ref(), shown.wide().cut),
            ("Under it", None)
        );
    }

    #[test]
    fn copies_a_shapes_text_and_an_arrows_caption_as_written() {
        let written = "  Indented first line\r\n\r\n    deeper second line \r\nthird line\n";
        let scene = train(vec![
            object(
                "obj_shape",
                "shape",
                1,
                json!({"kind": "text", "text": written}),
            ),
            object(
                "obj_arrow",
                "arrow",
                1,
                json!({"from": {"point": [40, 60]}, "to": {"point": [340, 260]}, "label": written}),
            ),
        ]);
        for id in ["obj_shape", "obj_arrow"] {
            let shown = inspector(&scene, id).shown;
            assert_eq!(
                shown.wide().text,
                "  Indented first line\n\n    deeper second line \nthird line"
            );
            assert_eq!((shown.copy.as_str(), shown.copy_whole), (written, None));
        }
    }

    #[test]
    fn copies_text_of_nothing_but_spaces_and_line_ends_as_written() {
        // As the review found it: 8 bytes that say nothing, which Copy took to be no text, and
        // copied the object's kind in place of.
        let blank = "  \r\n\r\n\t\n";
        let scene = train(vec![
            object(
                "obj_shape",
                "shape",
                1,
                json!({"kind": "text", "text": blank}),
            ),
            object(
                "obj_arrow",
                "arrow",
                1,
                json!({"from": {"point": [40, 60]}, "to": {"point": [340, 260]}, "label": blank}),
            ),
        ]);
        for id in ["obj_shape", "obj_arrow"] {
            let shown = inspector(&scene, id).shown;
            assert_eq!((shown.wide().text.as_ref(), shown.wide().cut), ("", None));
            assert_eq!(
                (shown.copy.as_bytes(), shown.copy_whole),
                (blank.as_bytes(), None)
            );
        }
    }

    #[test]
    fn lays_out_at_most_32_kib_of_plain_text_longer_than_its_markdown() {
        // As the review found it: a note of 32 KiB whose fenced code shows each line's tab as
        // three spaces, 54,599 bytes of plain text. The sheet shows 32 KiB of it, and says so.
        let markdown = format!(" ```\n{}```", "\tX\n".repeat(10_920));
        assert_eq!(markdown.len(), SHOWN_BYTES);
        let shown = inspector(&train(vec![note(1, &markdown)]), "obj_note").shown;
        assert_eq!(shown.wide().text.len(), SHOWN_BYTES);
        assert!(
            "   X\n"
                .repeat(10_920)
                .starts_with(shown.wide().text.as_ref())
        );
        assert_eq!(shown.wide().cut, Some((19_665, SHOWN_BYTES)));
        assert_eq!(
            (shown.copy.as_str(), shown.copy_whole),
            (markdown.as_str(), None)
        );
        assert_eq!(
            shown.notice(WIDE).unwrap(),
            "Shows the first 19 KiB of 32 KiB. C copies all of it."
        );
    }

    #[test]
    fn shows_only_the_start_of_a_vast_name_id_or_model() {
        // As the review found it: an asker's name of 256 KiB, which the window's thread took 55
        // ms to lay out. A line of what the object is shows the first line of each name, as far
        // as NAME_BYTES reach, cut on a character, and an ellipsis.
        let vast = format!("n{}", "é".repeat(128 * 1024));
        let brief = format!("n{}…", "é".repeat(127));
        let group = json!({
            "id": "obj_crowd", "type": "group", "rev": 1, "z": 0,
            "frame": {"x": 0, "y": 0, "w": 900, "h": 600},
            "props": {"title": format!("Crowd\n{vast}"), "members": [vast, "obj_ask"]},
        });
        let scene = board(
            "brd_one",
            vec![
                group,
                object(&vast, "terminal", 1, json!({"agent": {"model": vast}})),
                object(
                    "obj_ask",
                    "question",
                    2,
                    json!({"question": "Who asks?", "status": "open", "asker": {"name": vast}}),
                ),
            ],
        );
        let at = "At 40, 60   ·   300 × 200";
        assert_eq!(
            inspector(&scene, &vast).shown.about,
            [
                format!("terminal   ·   {brief}   ·   rev 1"),
                "In Crowd…".into(),
                at.into(),
                format!("Model {brief}"),
            ]
        );
        assert_eq!(
            inspector(&scene, "obj_ask").shown.about,
            [
                "question   ·   obj_ask   ·   rev 2".into(),
                "In Crowd…".into(),
                at.into(),
                format!("Asked by {brief}"),
            ]
        );
        assert_eq!(super::brief("short"), "short");
    }

    #[test]
    fn shows_and_copies_a_long_url_whole() {
        let url = format!(
            "https://example.test/{}?variant=blue",
            "segment/".repeat(28)
        );
        let scene = train(vec![object(
            "obj_link",
            "browser",
            1,
            json!({"title": "Docs", "url": url}),
        )]);
        let shown = inspector(&scene, "obj_link").shown;
        assert_eq!(
            (shown.wide().text.as_ref(), shown.copy.as_str(), shown.font),
            (url.as_str(), url.as_str(), BodyFont::Mono)
        );
        assert_eq!(shown.notice(WIDE), None);
    }

    #[test]
    fn a_title_the_heading_might_cut_shows_whole_above_the_text() {
        let titled = |title: &str| {
            let scene = train(vec![object(
                "obj_note",
                "note",
                1,
                json!({"title": title, "markdown": "Under it"}),
            )]);
            inspector(&scene, "obj_note").shown
        };
        // The heading holds 66 characters at most, on two lines of a panel 640 px wide.
        assert_eq!((heading_chars(960.), heading_chars(4000.)), (66, 66));
        let long = "Long heading word ".repeat(360);
        let shown = titled(&long);
        assert_eq!(shown.wide().title.as_deref(), Some(long.as_str()));
        assert!(long.starts_with(shown.heading.as_ref()) && shown.heading.chars().count() == 200);
        assert!(shown.title_chars > heading_chars(960.));
        // A short one shows only in the heading, unless the window is too narrow for it.
        let short = titled("Checklist");
        assert!(
            short.title_chars <= heading_chars(320.) && short.title_chars > heading_chars(200.)
        );
        // A title of more lines than one shows its first in the heading, and all of them above.
        let lines = titled("First\nSecond");
        assert_eq!(
            (lines.heading.as_ref(), lines.title_chars),
            ("First", usize::MAX)
        );
    }

    #[test]
    fn says_when_the_host_listed_only_the_start_of_a_note() {
        let listed = format!("{}…", "a".repeat(400));
        assert!(
            inspector(&train(vec![note(1, &listed)]), "obj_note")
                .shown
                .listed_start
        );
        let short = format!("{}…", "a".repeat(399));
        assert!(
            !inspector(&train(vec![note(1, &short)]), "obj_note")
                .shown
                .listed_start
        );
    }

    #[test]
    fn a_terminal_shows_its_whole_command_and_model() {
        let command = vec!["run".to_owned(), "x".repeat(300)];
        let scene = train(vec![object(
            "obj_term",
            "terminal",
            1,
            json!({"name": "Builder", "command": command, "cwd": "/work", "agent": {"model": "opus-ink"}}),
        )]);
        let shown = inspector(&scene, "obj_term").shown;
        assert_eq!(shown.heading, "Builder");
        assert_eq!(shown.about.last().unwrap(), "Model opus-ink");
        assert_eq!(shown.font, BodyFont::Mono);
        assert_eq!(
            shown.wide().text,
            format!("$ run {}\n/work", "x".repeat(300))
        );
    }
}
