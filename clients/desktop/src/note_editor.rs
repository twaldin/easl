//! Typing on the board: a note's text, a group's title and a shape's text are typed where they show.
//! Nothing is written while one has the keys. Once it is left, whatever took the keys from it, it goes
//! to the host as one step to undo. A text that the host does not have yet waits here and shows in its
//! place ([`Texts`]): for the link, for the clipboard, or for the user to choose between it and what
//! someone else wrote meanwhile.

use super::canvas_edit::{Drag, Finished, Replay};
use super::nav_history::pan_to;
use super::note_markdown::Hit;
use super::note_style::{SIDE, Style};
use super::note_text::{self, Part, Text};
use super::note_tiles::{Layout as NoteLayout, NoteTiles, Scroll as NoteScroll};
use super::scroll_bars::Bar;
use super::shortcuts_config::Action;
use super::text_page::{self, Go, Look, Page, Scroll, Shown, Want};
use super::{
    BODY_ZOOM, CAPTION_HEIGHT, CAPTION_TEXT, CanvasHit, CardText, ChromeTextSize, GROUP_HEADER, PREVIEW_GAP, PREVIEW_LINE, TILE_HEADER, Tool, Viewer, caption_middle, center,
    drawing_toolbar, editable, label_room, pixels, text_measure, titled, xy,
};
use crate::answering::{Keys, NOTE_BYTES, Pasted, byte_size, typed_key};
use crate::clipboard;
use crate::palette::{ACCENT, BOARD, ERROR, HAIRLINE, HEADER, HIGHLIGHT, INK, RAISED, STALE, TILE, drawing_color, rgb};
use crate::text_input::{
    self, Commit, Composition, Doc, Edit, Heard, Kept, Key, LINE, LINES, TextInput, Waiting, utf16_bytes,
};
use easl_desktop::{
    BatchEdit, BoardObject, Drawing, DrawingStyle, EditAction, EditOutcome, Frame, Kind, NoteKind, NoteText,
    Scene, ShapeKind, TransportError,
};
use gpui::{
    Bounds, ClipboardItem, Context, CursorStyle, Div, ElementInputHandler, EntityInputHandler, FontWeight, KeyDownEvent, Keystroke,
    MouseButton, MouseDownEvent, Pixels, Point, SharedString, UTF16Selection, Window, WindowTextSystem, canvas, div, prelude::*, px,
};
use std::{borrow::Cow, collections::HashMap, future::Future, ops::Range, rc::Rc};
use unicode_segmentation::UnicodeSegmentation;

/// A new note's size, in board units.
const NEW_NOTE: [f64; 2] = [280., 160.];
/// How high the bar is that offers two versions of a text.
const BAR: f64 = 26.;
/// More than any text of a drawing needs, which shows whole while it is typed.
const TALL: f64 = 4000.;
/// How wide a text grows before it wraps, unless it was dragged to a width.
const TEXT_WRAP: f64 = 320.;

/// Whose text is typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Subject {
    Note,
    Group,
    Shape(ShapeKind),
    Arrow,
}

/// A drawing or a group that was just made, whose label begins with the next letter.
pub(super) struct Fresh {
    step: u64,
    /// None until the host has it.
    pub(super) id: Option<String>,
    drawing: Option<(Frame, Drawing, DrawingStyle)>,
}

impl Fresh {
    pub(super) fn of(step: u64, action: &EditAction) -> Option<Self> {
        match action {
            EditAction::CreateDrawing { frame, drawing, style } if Subject::drawn(drawing).is_some() => {
                Some(Self { step, id: None, drawing: Some((*frame, drawing.clone(), *style)) })
            }
            EditAction::Batch { edit: BatchEdit::Group { .. }, .. } => Some(Self { step, id: None, drawing: None }),
            _ => None,
        }
    }
}

/// Whether `object` has a text to type.
pub(super) fn holds_text(object: &BoardObject) -> bool {
    Subject::of(object).is_some()
}

impl Subject {
    fn of(object: &BoardObject) -> Option<Self> {
        match object.kind {
            Kind::Note => Some(Self::Note),
            Kind::Group => Some(Self::Group),
            Kind::Shape => Some(object.shape()?.kind)
                .filter(|kind| matches!(kind, ShapeKind::Rect | ShapeKind::Ellipse | ShapeKind::Text)).map(Self::Shape),
            Kind::Arrow => object.arrow().map(|_| Self::Arrow),
            _ => None,
        }
    }

    /// Whose label a letter begins right after it was drawn.
    fn drawn(drawing: &Drawing) -> Option<Self> {
        match drawing {
            Drawing::Rect => Some(Self::Shape(ShapeKind::Rect)),
            Drawing::Ellipse => Some(Self::Shape(ShapeKind::Ellipse)),
            Drawing::Arrow { .. } => Some(Self::Arrow),
            Drawing::Text(_) | Drawing::Stroke(_) => None,
        }
    }

    fn one_line(self) -> bool {
        matches!(self, Self::Group | Self::Arrow)
    }

    /// The text of `object` as the board lists it.
    fn text(self, object: &BoardObject) -> &str {
        match self {
            Self::Note => object.preview(),
            Self::Group => object.own_title(),
            Self::Shape(_) | Self::Arrow => object.full_text(),
        }.unwrap_or_default()
    }

    fn noun(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Group => "group title",
            Self::Shape(_) => "shape's text",
            Self::Arrow => "arrow's label",
        }
    }
}

/// The object that a text is of, and the text that the host had for it when it was last read.
#[derive(Debug, PartialEq, Eq)]
struct Base {
    id: String,
    rev: u64,
    text: String,
}

/// A read of a note that the board lists only the start of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    Idle,
    Wanted,
    Reading,
}

/// A write that is on its way.
struct Sent {
    step: u64,
    text: String,
}

/// What came of a write of a text.
pub(super) enum Wrote {
    Text,
    /// It made this object, which is selected.
    Made(String),
    /// It took back the note that was made to type in.
    Unmade,
}

/// What a key did.
#[derive(Debug, PartialEq, Eq)]
enum Typed {
    /// It is not the text's: the app takes it.
    Pass,
    /// The platform types it.
    Input,
    /// It waits for the rest of the text.
    Early,
    Changed,
    Kept,
    Paste,
    /// Put this text on the clipboard.
    Copy(String),
    /// Put this text on the clipboard: it comes back, as what waits by this ID, if that does not take it.
    Cut(String, u64),
    /// Moves the caret by what shows, and selects as it goes if so.
    Go(Go, bool),
    Leave,
    /// Leaves, with the user's own version of a text that someone else changed too, or with theirs.
    Keep { mine: bool },
}

/// A text laid out where it is typed.
struct Laid {
    page: Rc<Page>,
    /// Its box on screen.
    area: Frame,
    look: Look,
    width: f32,
}

/// Where a text goes on screen, and how it is written.
struct Place {
    area: Frame,
    look: Look,
    /// How large it shows.
    scale: f64,
}

/// The box of a text on the board, which follows what is typed: as wide as it was dragged, else as the
/// text up to `TEXT_WRAP`, and as tall as its lines.
struct Fit {
    fonts: Rc<WindowTextSystem>,
    /// Of its text, of which 1 is the usual one.
    size: f64,
    /// How wide it was dragged.
    wrap: Option<f64>,
    /// The version of the text that `room` is for.
    version: u64,
    room: Option<[f64; 2]>,
}

/// A text that is typed, or that was and the host does not have yet.
pub(super) struct NoteEditor {
    subject: Subject,
    /// None for what the host has yet to make.
    base: Option<Base>,
    /// Where its object is, or goes.
    frame: Frame,
    fit: Option<Fit>,
    /// What the host makes for it, if that is no text.
    drawing: Option<Drawing>,
    style: DrawingStyle,
    doc: Text,
    waiting: Waiting<Text>,
    /// What an input method composes, which replaces text only once it commits.
    composition: Composition,
    /// The lines of what shows, unless it changed since.
    parts: Option<Vec<Part>>,
    /// Counts what changed the text.
    version: u64,
    /// Tells its pastes, its reads and its versions from any other's.
    session: u64,
    /// Its step in the history of this window, from when it was left on.
    pub(super) step: Option<u64>,
    /// A note made to type in, which goes again if nothing is.
    new: bool,
    /// Its object, which the host has yet to make, is selected then.
    selects: bool,
    /// Whether it is all of the note, which nothing is typed into before.
    whole: bool,
    /// Where a press put the caret before then, if not at the end, and with how many clicks.
    pressed: Option<(usize, usize)>,
    /// The keys since it was opened that wait for the whole of it, and whether each was held down.
    early: Vec<(KeyDownEvent, bool)>,
    read: Read,
    sent: Option<Sent>,
    /// What was sent as the link went, which may have landed.
    unsure: Option<String>,
    /// The last revision of its object that was compared with it. The board shows a later one once it
    /// has what the host has, if `behind`.
    seen: u64,
    behind: bool,
    /// What someone else made of the text meanwhile, and its revision.
    theirs: Option<(u64, String)>,
    /// Why the host did not take it.
    refused: Option<SharedString>,
    scroll: Scroll,
    laid: Option<Laid>,
    /// How far from the left the caret stays as it goes up and down.
    goal: Option<f32>,
    /// What a press selected, which a drag goes on from, and with how many clicks.
    grab: (Range<usize>, usize),
}

impl Fit {
    fn new(window: &Window, size: f64, wrap: Option<f64>) -> Self {
        Self { fonts: window.text_system().clone(), size, wrap, version: 0, room: None }
    }

    fn wrap(&self) -> f64 {
        self.wrap.unwrap_or(TEXT_WRAP * self.size)
    }
}

impl NoteEditor {
    fn new(subject: Subject, base: Option<Base>, frame: Frame) -> Self {
        let text = base.as_ref().map_or_else(String::new, |base| base.text.clone());
        let end = text.len();
        let mut doc = Text::new(text, if subject.one_line() { LINE } else { LINES }, NOTE_BYTES);
        doc.input_mut().select(end..end);
        Self {
            subject,
            seen: base.as_ref().map_or(0, |base| base.rev),
            base,
            frame,
            fit: None,
            drawing: None,
            style: DrawingStyle::default(),
            doc,
            waiting: Waiting::default(),
            composition: Composition::default(),
            parts: None,
            version: 0,
            session: 0,
            step: None,
            new: false,
            selects: false,
            whole: true,
            pressed: None,
            early: Vec::new(),
            read: Read::Idle,
            sent: None,
            unsure: None,
            behind: false,
            theirs: None,
            refused: None,
            scroll: Scroll::default(),
            laid: None,
            goal: None,
            grab: (0..0, 1),
        }
    }

    /// The text of `object`, which is `whole` if the board lists only its start and it was read.
    fn edit(object: &BoardObject, whole: Option<&str>) -> Option<Self> {
        let subject = Subject::of(object)?;
        let text = if object.listed_start() { whole.unwrap_or_default() } else { subject.text(object) };
        let base = Base { id: object.id.clone(), rev: object.rev, text: text.to_owned() };
        let mut editor = Self::new(subject, Some(base), object.frame);
        if object.listed_start() && whole.is_none() {
            (editor.whole, editor.read) = (false, Read::Wanted);
        }
        Some(editor)
    }

    fn id(&self) -> Option<&str> {
        self.base.as_ref().map(|base| base.id.as_str())
    }

    fn text(&self) -> &str {
        self.doc.text()
    }

    /// The text with a number for it that no other text has.
    pub(super) fn draft(&self) -> (&str, u64) {
        (self.text(), self.session << 32 | self.version)
    }

    /// The line that the caret is on, counted from 1.
    pub(super) fn line(&self) -> usize {
        self.text()[..self.doc.input().caret()].matches('\n').count() + 1
    }

    fn blank(&self) -> bool {
        self.text().trim().is_empty()
    }

    /// The host has yet to make its object, or the board to show it.
    fn loose(&self) -> bool {
        self.base.as_ref().is_none_or(|base| base.rev == 0)
    }

    /// Whether the host has another text than the user typed, as far as is known.
    fn dirty(&self) -> bool {
        self.base.as_ref().map_or(!self.blank(), |base| base.text != self.text())
    }

    fn moved(&mut self) {
        self.goal = None;
        self.scroll.want = Want::Caret;
    }

    fn touched(&mut self) {
        self.moved();
        self.parts = None;
        self.version += 1;
        self.refused = None;
    }

    // --- Keys ---

    fn key(&mut self, stroke: &Keystroke, held: bool) -> Typed {
        let m = stroke.modifiers;
        let (chord, plain) = (m.control || m.platform, !m.control && !m.platform && !m.alt);
        let key = stroke.key.as_str();
        let note = self.subject == Subject::Note;
        match key {
            "escape" if !chord => {
                return if self.unmark() { Typed::Changed } else if held { Typed::Kept } else { Typed::Leave };
            }
            "enter" if chord && !m.alt => {
                return if held || m.shift && self.theirs.is_none() { Typed::Kept } else { Typed::Keep { mine: !m.shift } };
            }
            "enter" if plain && !note && (self.subject.one_line() || !m.shift) => {
                return if held { Typed::Kept } else { Typed::Leave };
            }
            _ if !self.whole => {
                let moves = plain && matches!(key, "enter" | "tab" | "home" | "end" | "up" | "down" | "pageup" | "pagedown");
                return if moves || self.takes(stroke) { Typed::Early } else { Typed::Pass };
            }
            "enter" if plain => {
                self.unmark();
                self.break_line(note && !m.shift);
                return Typed::Changed;
            }
            "tab" if plain => {
                self.unmark();
                if note {
                    self.indent(m.shift);
                }
                return Typed::Changed;
            }
            "home" if plain => return Typed::Go(Go::RowStart, m.shift),
            "end" if plain => return Typed::Go(Go::RowEnd, m.shift),
            "up" if plain && !self.subject.one_line() => return Typed::Go(Go::Up(1), m.shift),
            "down" if plain && !self.subject.one_line() => return Typed::Go(Go::Down(1), m.shift),
            "pageup" if plain => return Typed::Go(Go::Up(self.page_rows()), m.shift),
            "pagedown" if plain => return Typed::Go(Go::Down(self.page_rows()), m.shift),
            _ => {}
        }
        if let Some(replay) = Replay::shortcut(stroke) {
            self.step(replay == Replay::Redo);
            return Typed::Changed;
        }
        match self.doc.input().key(stroke) {
            Some(Key::Edit(edit)) => {
                // A key that moves ends what an input method composes, which stays out of the text, and
                // one that erases ends it alone.
                if !(self.unmark() && matches!(edit, Edit::Erase(_))) {
                    self.apply(edit);
                }
                Typed::Changed
            }
            Some(Key::Kept) => Typed::Kept,
            Some(Key::Copy) => Typed::Copy(self.doc.input().selected().to_owned()),
            Some(Key::Cut) => {
                let (text, id) = self.cut();
                Typed::Cut(text, id)
            }
            Some(Key::Paste) => Typed::Paste,
            None if types_nothing(stroke) => Typed::Pass,
            None => Typed::Input,
        }
    }

    /// Whether `stroke` edits a text, or is typed in one.
    fn takes(&self, stroke: &Keystroke) -> bool {
        Replay::shortcut(stroke).is_some() || self.doc.input().key(stroke).is_some() || !types_nothing(stroke)
    }

    fn page_rows(&self) -> usize {
        self.laid.as_ref().map_or(1, |laid| (laid.page.rows()).saturating_sub(1).max(1))
    }

    fn apply(&mut self, edit: Edit) {
        let erases = matches!(edit, Edit::Erase(_));
        if self.waiting.edit(&mut self.doc, edit) && erases {
            self.touched();
        } else {
            self.moved();
        }
    }

    /// Types `text` over `at`, or over what is selected. Returns whether it had room.
    fn type_text(&mut self, at: Option<Kept>, text: &str) -> bool {
        let typed = self.waiting.type_text(&mut self.doc, at, text).is_some();
        if typed {
            self.touched();
        }
        typed
    }

    /// Enter, which goes on with a list if `lists`.
    fn break_line(&mut self, lists: bool) {
        let at = self.doc.input().selection();
        if lists && at.is_empty() && self.waiting.is_empty() {
            let (range, text) = note_text::enter(self.text(), at.start);
            self.type_text(Some(Kept::new(range)), &text);
        } else {
            self.type_text(None, "\n");
        }
    }

    fn indent(&mut self, back: bool) {
        if self.waiting.is_empty()
            && let Some((range, text, selection)) = note_text::indent(self.text(), self.doc.input().selection(), back)
            && self.type_text(Some(Kept::new(range)), &text)
        {
            self.waiting.select(&mut self.doc, selection.start, selection.end);
        }
    }

    /// Ticks the task whose text starts at `at`, or takes the tick back.
    fn tick(&mut self, at: usize) {
        if let Some((range, mark)) = note_text::tick(self.text(), at) {
            self.type_text(Some(Kept::new(range)), mark);
        }
    }

    /// Undo and redo in the text, once nothing waits for the clipboard.
    fn step(&mut self, redo: bool) {
        self.unmark();
        if self.waiting.is_empty() && self.doc.step(redo) {
            self.touched();
        }
    }

    fn cut(&mut self) -> (String, u64) {
        // What an input method composes goes first: its place would not follow the Cut.
        self.unmark();
        let text = self.doc.input().selected().to_owned();
        let id = self.waiting.cut(&mut self.doc);
        self.touched();
        (text, id)
    }

    /// A paste, which goes over what is selected once the clipboard answers.
    fn paste(&mut self) -> u64 {
        self.unmark();
        let id = self.waiting.paste(&mut self.doc);
        self.touched();
        id
    }

    /// The clipboard's answer to paste `id`. Returns what to say if it came to nothing.
    fn pasted(&mut self, id: u64, pasted: Option<Pasted>) -> Option<String> {
        // Something typed over it since.
        if !self.waiting.awaits(id) {
            return None;
        }
        if let Some(pasted) = pasted.as_ref().filter(|pasted| pasted.len() > NOTE_BYTES && !self.subject.one_line()) {
            let size = pasted.size();
            return self.settle(|doc, waiting, keep| waiting.too_long(doc, id, size, keep));
        }
        let text = pasted.map(|pasted| if self.subject.one_line() { pasted.into_line() } else { pasted.into_text() })
            .filter(|text| !text.is_empty());
        self.settle(|doc, waiting, keep| waiting.came(doc, id, text, keep))
    }

    /// The clipboard took the text of Cut `id`, or hands it back.
    fn cut_back(&mut self, id: u64, text: Option<String>) -> Option<String> {
        self.settle(|doc, waiting, keep| waiting.came(doc, id, text, keep))
    }

    fn settle(
        &mut self, came: impl FnOnce(&mut Text, &mut Waiting<Text>, &mut [Kept]) -> Option<Heard>,
    ) -> Option<String> {
        let mut keep = self.composition.held();
        let heard = came(&mut self.doc, &mut self.waiting, keep.as_mut_slice())?;
        self.composition.moved(self.doc.input(), keep);
        self.touched();
        let holds = || format!("A {} holds at most {}.", self.subject.noun(), byte_size(NOTE_BYTES));
        if heard.back {
            Some("The clipboard did not take the cut text: it is back.".into())
        } else if let Some(size) = heard.refused {
            Some(format!("Too long to paste: {size}. {}", holds()))
        } else {
            heard.full.then(holds)
        }
    }

    fn unmark(&mut self) -> bool {
        let changed = self.composition.unmark();
        if changed {
            self.parts = None;
        }
        changed
    }

    fn mark(&mut self, range: Option<Range<usize>>, text: &str, selected: Option<Range<usize>>) -> bool {
        let changed = self.composition.mark(self.doc.input(), range, text, selected, cfg!(target_os = "macos"));
        if changed {
            self.parts = None;
            self.moved();
        }
        changed
    }

    fn accept(&mut self) -> bool {
        let commit = self.composition.accept(self.doc.input());
        self.take(commit)
    }

    fn commit(&mut self, range: Option<Range<usize>>, text: &str) -> bool {
        let commit = self.composition.commit(self.doc.input(), range, text);
        self.take(commit)
    }

    fn take(&mut self, commit: Commit) -> bool {
        self.parts = None;
        match commit {
            Commit::Kept(changed) => changed,
            Commit::Type(at, text) => {
                self.type_text(at, &text);
                true
            }
        }
    }

    // --- The caret by what shows ---

    /// The end of the selection that is not the caret.
    fn anchor(&self) -> usize {
        let selection = self.doc.input().selection();
        if self.doc.input().reversed() { selection.end } else { selection.start }
    }

    fn with_shown<T>(&self, parts: &[Part], f: impl FnOnce(&Shown) -> T) -> T {
        let input = self.doc.input();
        let text = self.composition.visible(input);
        let (caret, selection, composed) = match self.composition.composing() {
            Some(composing) => {
                let start = composing.at.start;
                (start + composing.caret, 0..0, start..start + composing.text.len())
            }
            None => (input.caret(), input.selection(), 0..0),
        };
        f(&Shown { text: &text, parts, caret, selection, composed })
    }

    fn take_parts(&mut self) -> Vec<Part> {
        self.parts.take().unwrap_or_else(|| {
            note_text::parts(&self.composition.visible(self.doc.input()), self.subject == Subject::Note)
        })
    }

    fn go(&mut self, go: Go, selects: bool, window: &Window) {
        self.unmark();
        let parts = self.take_parts();
        let Some(laid) = &self.laid else { return };
        let mut goal = self.goal;
        let at = self.with_shown(&parts, |shown| text_page::go(shown, laid.look, laid.width, go, &mut goal, window));
        self.parts = Some(parts);
        let anchor = if selects { self.anchor() } else { at };
        self.waiting.select(&mut self.doc, anchor, at);
        self.moved();
        self.goal = goal.filter(|_| matches!(go, Go::Up(_) | Go::Down(_)));
    }

    /// What `clicks` select around `at`.
    fn around(&self, at: usize, clicks: usize) -> Range<usize> {
        let line = note_text::line_at(self.text(), at);
        match clicks {
            1 => at..at,
            2 => self.text()[line.clone()].split_word_bound_indices().map(|(start, word)| line.start + start..line.start + start + word.len())
                .find(|word| at < word.end).unwrap_or(at..at),
            _ => line,
        }
    }

    fn press(&mut self, at: usize, clicks: usize, selects: bool) {
        self.unmark();
        let from = if selects { self.anchor()..self.anchor() } else { self.around(at, clicks) };
        self.waiting.select(&mut self.doc, from.start, if selects { at } else { from.end });
        self.grab = (from, clicks);
        self.goal = None;
    }

    /// The pointer goes on from a press to `at`.
    fn drag(&mut self, at: Point<Pixels>) {
        let Some(laid) = &self.laid else { return };
        let (at, past) = (laid.page.index(at), laid.page.past(at));
        let (from, clicks) = self.grab.clone();
        let over = self.around(at, clicks);
        let (anchor, caret) = if over.start < from.start { (from.end, over.start) } else { (from.start, over.end.max(from.end)) };
        self.waiting.select(&mut self.doc, anchor, caret);
        self.scroll.by += past / 2.;
    }

    /// Scrolls by `delta` rows of a tile at 100%.
    fn scroll(&mut self, delta: f64) -> NoteScroll {
        let Some(laid) = self.laid.as_ref().filter(|laid| laid.page.more[usize::from(delta > 0.)]) else { return NoteScroll::Edge };
        self.scroll.by += (delta * PREVIEW_LINE) as f32 / laid.page.zoom();
        NoteScroll::Moved { repaint: true }
    }

    // --- Where it shows ---

    /// Where its text goes in the box of its object, which is at `frame` on screen: None if no text shows
    /// there, or it is too small.
    fn place(&self, object: Option<&BoardObject>, frame: Frame, zoom: f64, chrome: ChromeTextSize) -> Option<Place> {
        let prose = Style::of(NoteKind::Prose);
        let color = object.and_then(|object| object.shape().map(|shape| shape.color).or_else(|| Some(object.arrow()?.color)));
        let look = Look {
            size: prose.size, row: prose.line.into(), weight: FontWeight::NORMAL, color: drawing_color(color.unwrap_or(self.style.color)),
            markdown: false, wraps: true, middle: false,
        };
        match self.subject {
            Subject::Note => {
                let layout = NoteLayout::new(frame, zoom, object.map_or(1., |object| object.content_zoom))?;
                let bar = if self.theirs.is_some() { BAR } else { 0. };
                let area = Frame {
                    x: layout.rows.x + SIDE * zoom,
                    y: layout.rows.y + bar,
                    w: f64::from(layout.width) * layout.scale,
                    h: (layout.rows.h - bar).max(f64::from(prose.line) * layout.scale),
                };
                Some(Place { area, look: Look { markdown: true, ..look }, scale: layout.scale })
            }
            Subject::Group => titled(frame, zoom).then(|| {
                let scale = f64::from(CardText::new(chrome, zoom).group_title.0) / 15.;
                let h = 18. * scale;
                let area = Frame {
                    x: frame.x + 1. + 14. * zoom, y: frame.y + 1. + (GROUP_HEADER * zoom - h) / 2., w: frame.w - 2. - 28. * zoom, h,
                };
                Place { area, look: Look { size: 15., row: 18., weight: FontWeight::SEMIBOLD, wraps: false, ..look }, scale }
            }),
            Subject::Shape(ShapeKind::Text) => {
                let size = text_measure::SHAPE_TEXT * object.and_then(BoardObject::shape).map_or(1., |shape| shape.text_size);
                let look = Look { size: size as f32, row: (size * text_measure::SHAPE_LINE) as f32, ..look };
                let w = self.fit.as_ref().map_or(frame.w, |fit| fit.wrap() * zoom);
                (size * zoom >= 4.).then_some(Place { area: Frame { w, h: TALL * zoom, ..frame }, look, scale: zoom })
            }
            Subject::Shape(kind) => {
                let room = label_room(frame, zoom, kind == ShapeKind::Ellipse);
                let area = Frame { x: frame.x + room.x, y: frame.y + room.y, ..room };
                (zoom >= BODY_ZOOM && area.w >= 24. * zoom && area.h >= PREVIEW_LINE * zoom)
                    .then_some(Place { area, look: Look { row: PREVIEW_LINE as f32, middle: true, ..look }, scale: zoom })
            }
            Subject::Arrow => (zoom >= BODY_ZOOM).then(|| {
                let caption = self.base.as_ref().map_or("", |base| &base.text);
                let [x, y] = object.and_then(|object| caption_middle(object.frame, object.arrow()?.path(), caption))
                    .unwrap_or([frame.w / zoom / 2., frame.h / zoom / 2.]);
                let area = Frame {
                    x: frame.x + (x - 14.) * zoom,
                    y: frame.y + (y - CAPTION_HEIGHT / 2.) * zoom,
                    w: 28. * zoom,
                    h: CAPTION_HEIGHT * zoom,
                };
                Place { area, look: Look { size: CAPTION_TEXT, row: CAPTION_HEIGHT as f32, wraps: false, middle: true, ..look }, scale: zoom }
            }),
        }
    }

    fn fit(&mut self) {
        if let Some(fit) = &mut self.fit && (fit.room.is_none() || fit.version != self.version) {
            fit.version = self.version;
            let least = 2. * text_measure::SHAPE_TEXT * fit.size;
            fit.room = text_measure::shape(&fit.fonts, self.doc.input().text(), fit.size, Some(fit.wrap())).ok()
                .map(|[w, h]| [fit.wrap.unwrap_or(w.max(least)), h]);
        }
    }

    /// Its object's `frame`, at the size of what is typed.
    fn boxed(&self, frame: Frame) -> Frame {
        let room = self.fit.as_ref().filter(|_| self.base.is_none() || self.behind || self.dirty()).and_then(|fit| fit.room);
        room.map_or(frame, |[w, h]| Frame { w, h, ..frame })
    }

    fn lay_out(&mut self, object: Option<&BoardObject>, frame: Frame, zoom: f64, chrome: ChromeTextSize, window: &Window) {
        self.fit();
        let Some(Place { mut area, look, scale }) = self.place(object, frame, zoom, chrome) else {
            self.laid = None;
            return;
        };
        let parts = self.take_parts();
        let mut scroll = std::mem::take(&mut self.scroll);
        let mut size = [area.w, area.h].map(|length| (length / scale) as f32);
        let mut page = self.with_shown(&parts, |shown| Page::new(shown, look, &mut scroll, size, scale as f32, window));
        if self.subject == Subject::Arrow && page.wide() + 4. > size[0] {
            // As wide as its text, to both sides.
            size[0] = page.wide() + 4.;
            area = Frame { x: area.x - (f64::from(size[0]) - area.w) / 2., w: size[0].into(), ..area };
            page = self.with_shown(&parts, |shown| Page::new(shown, look, &mut scroll, size, scale as f32, window));
        }
        (self.parts, self.scroll) = (Some(parts), scroll);
        if self.subject != Subject::Note && !look.middle {
            area.h = area.h.min(f64::from(page.tall()) * scale);
            page.trim();
        }
        page.put(gpui::point(pixels(area.x), pixels(area.y)));
        self.laid = Some(Laid { page: Rc::new(page), area, look, width: size[0] });
    }

    /// What shows of it over the board: the text while it is `typing` or its object has yet to show, and
    /// what the user should know of it. Its object is at `frame` on screen.
    fn overlay(&self, typing: bool, frame: Frame, zoom: f64, live: bool, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Option<Div> {
        let at = |area: Frame| div().absolute().left(pixels(area.x)).top(pixels(area.y)).w(pixels(area.w)).h(pixels(area.h));
        let mut parts = Vec::new();
        if let Some(laid) = self.laid.as_ref().filter(|_| typing || self.loose()) {
            if self.loose() && self.subject == Subject::Note {
                parts.push(at(frame).bg(rgb(TILE)).border_1().border_color(rgb(HAIRLINE)).rounded(px(8.)));
            } else if typing && self.subject == Subject::Arrow {
                let area = Frame { x: laid.area.x - 6., w: laid.area.w + 12., ..laid.area };
                parts.push(at(area).bg(rgb(BOARD)).border_1().border_color(rgb(ACCENT)).rounded(px(5.)));
            } else if typing && self.loose() {
                // Clear of the caret.
                let frame = Frame { x: frame.x - 4., y: frame.y - 2., w: frame.w + 8., h: frame.h + 4. };
                parts.push(at(frame).border_1().border_color(rgb(ACCENT)));
            }
            let page = laid.page.clone();
            parts.push(at(laid.area).cursor(CursorStyle::IBeam).child(
                canvas(|_, _, _| {}, move |bounds, _, window, cx| page.paint(bounds, typing, window, cx)).size_full(),
            ));
        }
        let note = self.subject == Subject::Note;
        if self.theirs.is_some() && let Some(id) = self.id() {
            let y = if note { (TILE_HEADER + PREVIEW_GAP) * zoom } else { frame.h + 4. };
            parts.push(at(Frame { x: frame.x + 1., y: frame.y + y, w: (frame.w - 2.).max(180.), h: BAR }).child(versions(id, frame.w, chrome, cx)));
        }
        let notice = match &self.refused {
            Some(reason) => Some((SharedString::from(format!("Not saved: {reason}")), ERROR)),
            None => (!live && self.dirty()).then(|| ("Not saved yet".into(), STALE)),
        };
        if let Some((text, color)) = notice {
            let y = if note { frame.h - 22. } else { frame.h + 4. };
            parts.push(at(Frame { x: frame.x + 5., y: frame.y + y, w: (frame.w - 10.).max(120.), h: 18. }).flex().child(
                div().truncate().px(px(5.)).rounded(px(4.)).bg(rgb(RAISED)).text_size(chrome.px(11.)).line_height(px(18.))
                    .text_color(rgb(color)).child(text),
            ));
        }
        (!parts.is_empty()).then(|| div().absolute().top_0().left_0().children(parts))
    }

    // --- The host ---

    /// Takes up what the board has for its object now. Returns whether there is still something to type
    /// in or to save.
    fn observe(&mut self, scene: &Scene) -> bool {
        // Its verdict says more.
        if self.sent.is_some() {
            return true;
        }
        let Some(base) = &self.base else {
            // It may have been made as the link went.
            if let Some(text) = self.unsure.take()
                && let Some(object) = scene.on_board().find(|object| {
                    [object.frame.x, object.frame.y] == [self.frame.x, self.frame.y] && Subject::of(object) == Some(self.subject) && self.subject.text(object) == text
                })
            {
                self.seen = object.rev;
                self.base = Some(Base { id: object.id.clone(), rev: object.rev, text });
            }
            return true;
        };
        let Some(object) = scene.object(&base.id).filter(|object| !object.archived()) else {
            if self.loose() {
                return true;
            }
            // Someone deleted it: what was typed since makes it again, unless that was only its label.
            if !self.dirty() || !matches!(self.subject, Subject::Note | Subject::Shape(ShapeKind::Text)) {
                return false;
            }
            (self.base, self.theirs, self.unsure, self.seen, self.behind) = (None, None, None, 0, false);
            return true;
        };
        self.frame = object.frame;
        if object.rev <= self.seen {
            return true;
        }
        self.seen = object.rev;
        if object.listed_start() {
            self.read = Read::Wanted;
        } else {
            let text = self.subject.text(object).to_owned();
            self.theirs(object.rev, text);
        }
        true
    }

    /// The host has `text` for it, at `rev`.
    fn theirs(&mut self, rev: u64, text: String) {
        let unsure = self.unsure.take();
        self.behind = false;
        let Some(base) = &mut self.base else { return };
        let same = text == base.text || text == self.doc.text() || unsure.as_ref() == Some(&text);
        if !same && (base.text != self.doc.text() || !self.composition.is_empty() || !self.waiting.is_empty()) {
            self.theirs = Some((rev, text));
            return;
        }
        (base.rev, self.theirs) = (rev, None);
        if !same {
            self.doc.follow(&text);
            self.parts = None;
            self.version += 1;
        }
        self.base.as_mut().unwrap().text = text;
    }

    /// The whole note, or why it could not be read.
    fn read(&mut self, read: Result<NoteText, TransportError>) {
        self.read = Read::Idle;
        match read {
            Ok(note) if self.whole => {
                self.seen = self.seen.max(note.rev);
                self.theirs(note.rev, note.markdown);
            }
            Ok(note) => {
                let end = note.markdown.len();
                self.doc = Text::new(note.markdown.clone(), LINES, NOTE_BYTES);
                self.doc.input_mut().select(end..end);
                self.touched();
                self.whole = true;
                if let Some((at, clicks)) = self.pressed.take() {
                    self.press(self.text().floor_char_boundary(at.min(end)), clicks, false);
                }
                self.seen = self.seen.max(note.rev);
                if let Some(base) = &mut self.base {
                    (base.rev, base.text) = (note.rev, note.markdown);
                }
            }
            // The next snapshot tells more, or the next link.
            Err(TransportError::Unconfirmed | TransportError::Unsent) => self.behind = true,
            Err(TransportError::Server { code, .. }) if code == "not_found" => self.behind = true,
            Err(error) => self.refused = Some(error.to_string().into()),
        }
    }

    /// Whether the host has all of it, as the board shows.
    fn settled(&self) -> bool {
        if self.sent.is_some() || self.unsure.is_some() || !self.waiting.is_empty() {
            return false;
        }
        match &self.base {
            None => self.blank(),
            Some(_) if !self.whole => self.early.is_empty(),
            Some(base) => !self.behind && self.read == Read::Idle && self.theirs.is_none()
                && base.text == self.text() && !(self.new && self.blank()),
        }
    }

    /// Whether the host can take what was typed now.
    fn goes(&self) -> bool {
        self.sent.is_none() && self.unsure.is_none() && !self.behind && self.theirs.is_none() && self.refused.is_none()
            && self.read == Read::Idle && self.whole && self.waiting.is_empty() && !self.settled()
    }

    /// The write that gives the host what was typed, if it can go now.
    fn action(&mut self) -> Option<EditAction> {
        if !self.goes() {
            return None;
        }
        self.fit();
        let text = self.text().to_owned();
        let Some(base) = &self.base else { return Some(self.creation()) };
        let (id, rev) = (base.id.clone(), base.rev);
        Some(match self.subject {
            // A note that nothing was typed in goes, and so does a text without letters.
            Subject::Note if self.new && self.blank() => EditAction::Delete { id },
            Subject::Shape(ShapeKind::Text) if self.blank() => EditAction::Delete { id },
            Subject::Note => EditAction::Note { id, rev, title: None, markdown: Some(text) },
            Subject::Group => EditAction::Label { id, rev, frame: None, prop: "title", text },
            Subject::Arrow => EditAction::Label { id, rev, frame: None, prop: "label", text },
            Subject::Shape(_) => {
                let frame = self.fit.is_some().then(|| self.boxed(self.frame));
                EditAction::Label { id, rev, frame, prop: "text", text }
            }
        })
    }

    /// The write that makes its object.
    pub(super) fn creation(&self) -> EditAction {
        let text = self.text().to_owned();
        match self.subject {
            Subject::Note => EditAction::CreateNote { frame: self.frame, title: String::new(), markdown: text },
            _ => EditAction::CreateDrawing {
                frame: self.boxed(self.frame), drawing: self.drawing.clone().unwrap_or(Drawing::Text(text)), style: self.style,
            },
        }
    }

    pub(super) fn sending(&mut self, step: u64) {
        // A label goes to its drawing once that is made.
        let label = self.base.is_none() && self.drawing.is_some();
        self.sent = Some(Sent { step, text: if label { String::new() } else { self.text().to_owned() } });
    }

    fn wrote(&mut self, result: Result<EditOutcome, TransportError>) -> Wrote {
        let Some(sent) = self.sent.take() else { return Wrote::Text };
        match result {
            Ok(EditOutcome::Created(id)) => {
                (self.behind, self.seen) = (true, 0);
                let made = if self.selects { Wrote::Made(id.clone()) } else { Wrote::Text };
                if !self.new {
                    self.step = None;
                }
                self.base = Some(Base { id, rev: 0, text: sent.text });
                return made;
            }
            Ok(EditOutcome::Deleted) => {
                (self.base, self.seen) = (None, 0);
                return if self.new { Wrote::Unmade } else { Wrote::Text };
            }
            Ok(_) => {
                (self.behind, self.step, self.new) = (true, None, false);
                if let Some(base) = &mut self.base {
                    base.text = sent.text;
                }
            }
            // The next snapshot shows what it is now.
            Err(TransportError::Server { code, .. }) if matches!(code.as_str(), "conflict" | "not_found") => self.behind = true,
            Err(TransportError::Unconfirmed | TransportError::Unsent) => self.unsure = Some(sent.text),
            Err(error) => self.refused = Some(error.to_string().into()),
        }
        Wrote::Text
    }

    /// Nothing that was asked of the host on this link is answered any more.
    fn lost(&mut self) {
        if let Some(sent) = self.sent.take() {
            self.unsure = Some(sent.text);
        }
        if self.read == Read::Reading {
            self.read = Read::Wanted;
        }
        // Another opening of the board can have another text at the same revision.
        (self.step, self.seen) = (None, 0);
    }

    /// Over what someone else wrote.
    fn keep_mine(&mut self) {
        if let (Some((rev, text)), Some(base)) = (self.theirs.take(), &mut self.base) {
            (base.rev, base.text) = (rev, text);
        }
    }
}

/// The choice between the text that is typed in the object `id` and what someone else wrote there.
fn versions(id: &str, width: f64, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
    let button = |label: &'static str, key: &'static str, mine: bool| {
        let id = id.to_owned();
        let (tip, size) = (SharedString::from(format!("{label}   {key}")), chrome.px(12.));
        div().id(label).flex_none().px(px(6.)).rounded(px(4.)).bg(rgb(RAISED)).text_color(rgb(INK)).cursor_pointer()
            .hover(|button| button.bg(rgb(HIGHLIGHT)))
            .active(|button| button.opacity(0.7))
            .tooltip(move |_, cx| cx.new(|_| drawing_toolbar::Tip(tip.clone(), size)).into())
            .child(label)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |viewer, _, window, cx| viewer.keep_text(&id, mine, window, cx)))
    };
    let mac = cfg!(target_os = "macos");
    div().size_full().flex().items_center().gap(px(4.)).px(px(6.)).bg(rgb(HEADER)).border_b_1().border_color(rgb(HAIRLINE))
        .cursor(CursorStyle::Arrow).text_size(chrome.px(11.)).line_height(px(18.))
        .child(div().flex_1().min_w_0().truncate().text_color(rgb(STALE)).when(width >= 260., |label| label.child("Changed by someone else")))
        .child(button("Keep theirs", if mac { "⇧⌘↩" } else { "Ctrl+Shift+Enter" }, false))
        .child(button("Keep mine", if mac { "⌘↩" } else { "Ctrl+Enter" }, true))
}

/// Whether `stroke` is a chord or a function key, which the app takes unless a text has a use for it.
fn types_nothing(stroke: &Keystroke) -> bool {
    let m = stroke.modifiers;
    m.control || m.platform || m.alt && stroke.key_char.is_none()
        || stroke.key.strip_prefix('f').is_some_and(|number| !number.is_empty() && number.bytes().all(|digit| digit.is_ascii_digit()))
}

/// The texts of a board that the host does not have yet.
#[derive(Default)]
pub(super) struct Texts {
    /// The one that has the keys.
    pub(super) open: Option<NoteEditor>,
    /// Those that were left, in their order.
    pub(super) left: Vec<NoteEditor>,
    /// Those that lost to what someone else wrote, by the step whose undo brings each back.
    pub(super) let_go: HashMap<u64, NoteEditor>,
    /// Where a press is on the text of a note. A drag from there selects text, and a click types there.
    pressed: Option<Spot>,
    /// A drag is under way, which began with the board as it is: nothing is written until it ends.
    pub(super) held: bool,
    pub(super) fresh: Option<Fresh>,
    /// The selected tiles close once what was typed in them is saved, and whether the next one is
    /// selected then.
    pub(super) closing: Option<bool>,
}

/// A place in the text of a note, and how far below the top of its text it shows, at 100%.
#[derive(Clone, Debug)]
struct Spot {
    id: String,
    at: usize,
    y: f32,
}

impl Texts {
    fn all(&mut self) -> impl Iterator<Item = &mut NoteEditor> {
        self.open.iter_mut().chain(&mut self.left)
    }

    fn by_session(&mut self, session: u64) -> Option<&mut NoteEditor> {
        self.all().find(|editor| editor.session == session)
    }

    /// The text of the object `id` that was left, and that the host may not have yet.
    fn left(&self, id: &str) -> Option<&NoteEditor> {
        self.left.iter().find(|editor| editor.id() == Some(id))
    }

    pub(super) fn typing(&self, id: &str) -> Option<&NoteEditor> {
        self.open.as_ref().filter(|editor| editor.id() == Some(id))
    }

    /// The text to draw the note `id` with in place of the board's.
    pub(super) fn draft(&self, id: &str) -> Option<(&str, u64)> {
        self.left(id).filter(|editor| editor.whole).map(NoteEditor::draft)
    }

    /// `object` with the label that it shows while that is typed, and until the board has it.
    pub(super) fn labeled(&self, object: &BoardObject) -> Option<BoardObject> {
        if object.kind == Kind::Note {
            return None;
        }
        // A space, as a group without a title shows what it is.
        self.typing(&object.id).map(|_| object.showing(" ")).or_else(|| Some(object.showing(self.left(&object.id)?.text())))
    }

    /// Whether someone else changed the text of `id` while it was typed.
    pub(super) fn split(&self, id: &str) -> bool {
        self.typing(id).or_else(|| self.left(id)).is_some_and(|editor| editor.theirs.is_some())
    }

    pub(super) fn observe(&mut self, scene: &Scene) {
        if self.open.as_mut().is_some_and(|editor| !editor.observe(scene)) {
            self.open = None;
        }
    }

    pub(super) fn next(&mut self, scene: &Scene) -> Option<(&mut NoteEditor, EditAction)> {
        if self.held {
            return None;
        }
        self.left.retain_mut(|editor| editor.observe(scene) && !editor.settled());
        self.left.iter_mut().find_map(|editor| editor.action().map(|action| (editor, action)))
    }

    /// Whether what is typed belongs to what `step` makes.
    pub(super) fn awaits(&mut self, step: u64) -> bool {
        self.all().any(|editor| editor.sent.as_ref().is_some_and(|sent| sent.step == step))
    }

    /// The host made `id` in `step`.
    pub(super) fn made(&mut self, step: u64, id: &str) {
        if let Some(fresh) = self.fresh.as_mut().filter(|fresh| fresh.step == step) {
            fresh.id = Some(id.to_owned());
        }
    }

    pub(super) fn wrote(&mut self, step: u64, result: Result<EditOutcome, TransportError>) -> Wrote {
        self.all().find(|editor| editor.sent.as_ref().is_some_and(|sent| sent.step == step))
            .map_or(Wrote::Text, |editor| editor.wrote(result))
    }

    pub(super) fn lost(&mut self) {
        self.all().for_each(NoteEditor::lost);
    }

    /// The tiles `ids` go, and what was typed in them with them.
    pub(super) fn forget(&mut self, ids: &[String]) {
        self.left.retain(|editor| editor.id().is_none_or(|id| !ids.iter().any(|gone| gone == id)));
    }

    /// Whether the host takes more of it while the link stays.
    pub(super) fn saving(&self) -> bool {
        self.left.iter().any(|editor| editor.sent.is_some() || editor.loose() && editor.base.is_some() || editor.goes())
    }

    /// What waits for the clipboard does so no more, as its board is not here when that answers.
    pub(super) fn park(&mut self) {
        for editor in self.all().filter(|editor| !editor.waiting.is_empty()) {
            clipboard::abandon(editor.session);
            editor.waiting.cancel(&mut editor.doc);
            editor.touched();
        }
        (self.held, self.closing, self.pressed, self.fresh) = (false, None, None, None);
        self.let_go.clear();
    }

    /// The writes of what was left, as the window or its tab is about to go.
    pub(super) fn last(&mut self) -> Vec<EditAction> {
        self.park();
        self.lost();
        self.left.iter_mut().filter_map(|editor| {
            // What was on its way is refused if it landed, but a second note would not be.
            editor.unsure = editor.unsure.take().filter(|_| editor.base.is_none());
            editor.behind = false;
            editor.action()
        }).collect()
    }
}

/// Scrolls the note `id` by `delta` rows, or its text while that is typed.
pub(super) fn scroll(texts: &mut Texts, notes: &mut NoteTiles, id: &str, rev: u64, delta: f64) -> NoteScroll {
    match texts.open.as_mut().filter(|editor| editor.id() == Some(id)) {
        Some(editor) => editor.scroll(delta),
        None => notes.scroll(id, rev, delta),
    }
}

/// The scroll bar of the note `id`, whose text shows in `rows` on a tile drawn at `zoom`.
pub(super) fn bar(texts: &Texts, notes: &NoteTiles, id: &str, rev: u64, rows: Frame, zoom: f64) -> Option<Bar> {
    let Some(editor) = texts.open.as_ref().filter(|editor| editor.id() == Some(id)) else {
        let [first, visible, most] = notes.scrolled(id, rev)?;
        let long = (rows.h * visible / (most + visible)).clamp(6., rows.h);
        return Some(Bar::right_of(rows, zoom, [(rows.h - long) * first / most, long], most * rows.h / visible / PREVIEW_LINE));
    };
    let laid = editor.laid.as_ref()?;
    let [at, long] = laid.page.thumb()?.map(f64::from);
    let area = Frame { y: laid.area.y, h: laid.area.h, ..rows };
    // How high all of it is shows only as far as it is laid out.
    Some(Bar::right_of(area, zoom, [at * area.h, long * area.h], (area.h / long - area.h) / PREVIEW_LINE))
}

impl Viewer {
    /// A new note, which is typed in at once.
    pub(super) fn new_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_text();
        let Some(epoch) = self.edit_scene().map(|scene| scene.epoch) else {
            self.edits.notice = Some("Board editing is unavailable.".into());
            return;
        };
        if self.camera.zoom() < BODY_ZOOM {
            self.camera.zoom_to(1., center(self.viewport(window)));
        }
        let frame = self.new_tile_frame(NEW_NOTE, window);
        self.camera = pan_to(self.camera, frame, self.clear_of_chrome(self.viewport(window)));
        let mut editor = NoteEditor::new(Subject::Note, None, frame);
        (editor.new, editor.selects) = (true, true);
        self.selection.clear();
        self.type_in(editor, window, cx);
        if let Some(edit) = self.edits.make_text(epoch) {
            self.send_edit(edit);
        }
    }

    /// A new text on the board, which the host makes once something is typed. It wraps at the width it
    /// was `dragged`.
    pub(super) fn new_shape_text(&mut self, frame: Frame, dragged: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut editor = NoteEditor::new(Subject::Shape(ShapeKind::Text), None, frame);
        editor.style = self.drawing_style;
        editor.fit = Some(Fit::new(window, 1., dragged.then_some(frame.w)));
        self.selection.clear();
        self.type_in(editor, window, cx);
    }

    /// Types in the selected note, or in the label of the selected group or shape: at its end, or where a
    /// long note is scrolled to.
    pub(super) fn edit_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.edit_scene() else {
            self.edits.notice = Some("Board editing is unavailable.".into());
            return;
        };
        let Some(object) = self.selection.single().and_then(|id| scene.object(id)) else { return };
        if !holds_text(object) {
            self.edits.notice = Some("Only notes, groups, arrows, and rectangles, ellipses or text can be edited.".into());
            return;
        }
        let object = object.clone();
        let spot = (object.kind == Kind::Note && !self.notes.shows_all(&object.id)).then(|| {
            let layout = NoteLayout::new(self.camera.screen_frame(object.frame), self.camera.zoom(), object.content_zoom)?;
            match self.notes.hit(&object, layout, [layout.rows.x + 8., layout.rows.y + 1.], window)? {
                Hit::Text(at, _) | Hit::Task(at) => Some(Spot { id: object.id.clone(), at, y: 0. }),
            }
        }).flatten();
        if self.edit_text(&object, spot, window, cx) {
            self.show_text(window);
        }
    }

    /// Begins the label of what was just drawn with `stroke`. Returns whether that is a letter.
    pub(super) fn label_fresh(&mut self, stroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(fresh) = self.edits.texts.fresh.take() else { return false };
        let m = stroke.modifiers;
        let letter = stroke.key_char.clone().filter(|text| {
            !(m.control || m.alt || m.platform || m.function) && !text.is_empty() && text.chars().all(char::is_alphanumeric)
        });
        let (Some(letter), Some(scene)) = (letter, self.edit_scene()) else { return false };
        if self.tool != Tool::Select || self.drag.is_some() || self.space_down || self.drawer {
            return false;
        }
        let opened = if let Some(object) = fresh.id.as_ref().and_then(|id| scene.object(id)).cloned() {
            self.edit_text(&object, None, window, cx)
        } else if let Some((frame, drawing, style)) = fresh.drawing && let Some(subject) = Subject::drawn(&drawing) {
            let base = fresh.id.map(|id| Base { id, rev: 0, text: String::new() });
            let mut editor = NoteEditor::new(subject, base, frame);
            editor.behind = editor.base.is_some();
            editor.sent = editor.base.is_none().then(|| Sent { step: fresh.step, text: String::new() });
            (editor.drawing, editor.style, editor.selects) = (Some(drawing), style, true);
            let room = self.make_room(&editor, None, window);
            if room {
                self.type_in(editor, window, cx);
            }
            room
        } else {
            false
        };
        if opened {
            if let Some(editor) = &mut self.edits.texts.open {
                // A group has a title from the start.
                editor.apply(Edit::All);
                editor.type_text(None, &letter);
            }
            self.show_text(window);
            window.notify_text_input_changed(&self.keyboard);
        }
        opened
    }

    /// Enter on a selected note or arrow, or on a shape with a text.
    pub(super) fn text_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let typed = self.edit_scene().and_then(|scene| scene.object(self.selection.single()?))
            .is_some_and(|object| matches!(Subject::of(object), Some(Subject::Note | Subject::Shape(_) | Subject::Arrow)));
        if typed {
            self.edit_selected(window, cx);
        }
        typed
    }

    /// Types in `object`, with the caret at `spot`. Returns whether there is room to.
    fn edit_text(&mut self, object: &BoardObject, spot: Option<Spot>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.leave_text();
        let left = &mut self.edits.texts.left;
        let editor = match left.iter().position(|editor| editor.id() == Some(&object.id)) {
            Some(index) => Some(left.remove(index)),
            None => NoteEditor::edit(object, self.notes.markdown(object)),
        };
        let Some(mut editor) = editor else { return false };
        if !editor.new {
            editor.step = None;
        }
        if let Some(shape) = object.shape().filter(|shape| shape.kind == ShapeKind::Text) && editor.fit.is_none() {
            let mut fit = Fit::new(window, shape.text_size, None);
            // One that is as wide as its text grows on with it.
            let grown = text_measure::shape(&fit.fonts, editor.text(), fit.size, Some(fit.wrap()));
            fit.wrap = grown.is_ok_and(|[w, _]| (w - object.frame.w).abs() > 2.).then_some(object.frame.w);
            editor.fit = Some(fit);
        }
        if !self.make_room(&editor, Some(object), window) {
            if !editor.settled() {
                self.edits.leave_text(editor);
            }
            return false;
        }
        editor.scroll = Scroll::default();
        editor.scroll.want = Want::Caret;
        if let Some(Spot { at: spot_at, y, .. }) = spot {
            let at = editor.text().floor_char_boundary(spot_at.min(editor.text().len()));
            editor.waiting.select(&mut editor.doc, at, at);
            editor.scroll.want = Want::CaretAt(y);
            editor.pressed = (!editor.whole).then_some((spot_at, 1));
        }
        self.selection.select(&object.id);
        self.type_in(editor, window, cx);
        true
    }

    /// Zooms to where the text of `object` has room to type in, if it has none. Returns whether it has.
    fn make_room(&mut self, editor: &NoteEditor, object: Option<&BoardObject>, window: &Window) -> bool {
        let chrome = self.chrome_text();
        let has_room = |camera: super::Camera| {
            editor.place(object, camera.screen_frame(editor.frame), camera.zoom(), chrome).is_some()
        };
        if has_room(self.camera) {
            return true;
        }
        let mut camera = self.camera;
        camera.zoom_to(1., center(self.viewport(window)));
        if has_room(camera) {
            self.camera = camera;
            return true;
        }
        self.edits.notice = Some("There is no room to type here. Make it larger first.".into());
        false
    }

    fn type_in(&mut self, mut editor: NoteEditor, window: &mut Window, cx: &mut Context<Self>) {
        if editor.session == 0 {
            editor.session = self.answering.stretch();
        }
        self.leave_tile(window, cx);
        self.space_down = false;
        self.drag = None;
        self.edits.texts.open = Some(editor);
        self.latch_key();
        window.notify_text_input_changed(&self.keyboard);
        cx.notify();
    }

    /// Takes the keys from what is typed, which goes to the host.
    pub(super) fn leave_text(&mut self) {
        self.leave_typed(false);
    }

    fn leave_typed(&mut self, selects: bool) {
        let Some(mut editor) = self.edits.texts.open.take() else { return };
        editor.selects = selects;
        // Letters that an input method still composes show in the text, so they stay. An accent alone goes.
        if editor.composition.composing().is_some_and(|composing| composing.text.chars().any(char::is_alphanumeric)) {
            editor.accept();
        } else {
            editor.unmark();
        }
        if let (Some(id), Some(laid)) = (editor.id(), &editor.laid) {
            let top = laid.page.top().min(editor.text().len());
            self.notes.show_from(id, note_text::line_at(editor.text(), top).end);
        }
        if matches!(self.drag, Some(Drag::Text(_))) {
            self.drag = None;
        }
        if !editor.settled() {
            self.edits.leave_text(editor);
        }
        self.latch_key();
    }

    /// Leaves what is typed once something else has the keys, or another tile is selected.
    pub(super) fn settle_text(&mut self) {
        // A menu of the window acts on what is typed.
        let dialogs = self.dialogs().into_iter().filter(|open| *open).count() > usize::from(self.bar_menu_open());
        let Some(editor) = &mut self.edits.texts.open else { return };
        let mut elsewhere = dialogs || self.drawer || self.tool != Tool::Select && self.tool != Tool::Move
            || self.composer.focused() || self.terminals.typing().is_some() || !matches!(self.answering.keys(), Keys::Browse);
        if let Some(base) = editor.base.as_ref().filter(|base| base.rev > 0) {
            if std::mem::take(&mut editor.selects) {
                self.selection.select(&base.id);
            }
            elsewhere |= self.selection.single() != Some(&base.id) || self.browsers.typing(Some(&base.id));
        }
        if elsewhere {
            self.leave_text();
        }
    }

    /// Has the text that is typed on screen, large enough to read.
    fn show_text(&mut self, window: &Window) {
        let Some(editor) = &self.edits.texts.open else { return };
        let object = self.scene.as_ref().zip(editor.id()).and_then(|(scene, id)| scene.object(id));
        let (frame, chrome) = (editor.frame, self.chrome_text());
        let viewport = self.clear_of_chrome(self.viewport(window));
        let place = |camera: &super::Camera| editor.place(object, camera.screen_frame(frame), camera.zoom(), chrome);
        if place(&self.camera).is_some_and(|place| viewport.intersects(place.area)) {
            return;
        }
        let mut camera = self.camera;
        if place(&camera).is_none() {
            camera.zoom_to(1., center(viewport));
        }
        self.camera = pan_to(camera, frame, viewport);
    }

    /// Returns whether what is typed takes the key.
    pub(super) fn text_key(&mut self, event: &KeyDownEvent, held: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.edits.texts.open.is_none() {
            return false;
        }
        let stroke = typed_key(event);
        let held = held || self.answering.repeats(&event.keystroke);
        let m = stroke.modifiers;
        if stroke.key == "r" && m.control != m.platform && !m.alt && !m.shift && !m.function && self.availability.retries() {
            cx.stop_propagation();
            if !self.answering.held(&event.keystroke, held) {
                self.connect(window, cx);
                cx.notify();
            }
            return true;
        }
        let Some(editor) = &mut self.edits.texts.open else { return false };
        let session = editor.session;
        let typed = editor.key(&stroke, held);
        if matches!(typed, Typed::Early) {
            editor.early.push((event.clone(), held));
        }
        // The app takes a press that is not for the text as a new one.
        if !matches!(typed, Typed::Pass) {
            self.answering.held(&event.keystroke, held);
        }
        match typed {
            Typed::Pass => return false,
            Typed::Input => return true,
            Typed::Kept | Typed::Early => {
                cx.stop_propagation();
                return true;
            }
            typed => self.act_on(session, typed, window, cx),
        }
        cx.stop_propagation();
        window.notify_text_input_changed(&self.keyboard);
        cx.notify();
        true
    }

    /// Types what waited for the whole of the text `session`, which may have been left since.
    fn type_early_text(&mut self, session: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.edits.texts.by_session(session).filter(|editor| editor.whole) else { return };
        for (event, held) in std::mem::take(&mut editor.early) {
            let Some(editor) = self.edits.texts.by_session(session) else { return };
            let stroke = typed_key(&event);
            match editor.key(&stroke, held) {
                Typed::Input => {
                    if let Some(text) = &stroke.key_char {
                        editor.commit(None, text);
                    }
                }
                typed => self.act_on(session, typed, window, cx),
            }
        }
        window.notify_text_input_changed(&self.keyboard);
    }

    /// Does what a key of the text `session` asks for beyond the text.
    fn act_on(&mut self, session: u64, typed: Typed, window: &mut Window, cx: &mut Context<Self>) {
        match typed {
            Typed::Pass | Typed::Input | Typed::Kept | Typed::Early => {}
            Typed::Changed => self.show_text(window),
            Typed::Go(go, selects) => {
                if let Some(editor) = self.edits.texts.by_session(session) {
                    editor.go(go, selects, window);
                }
                self.show_text(window);
            }
            Typed::Paste => self.paste_text(session, cx),
            Typed::Copy(text) => clipboard::write(cx, text).detach(),
            Typed::Cut(text, id) => Self::cut(window, cx, text, move |viewer, back, _, _| {
                let Some(editor) = viewer.edits.texts.by_session(session) else { return false };
                let notice = editor.cut_back(id, back);
                viewer.warn_text(notice);
                true
            }),
            Typed::Leave => self.leave_typed(true),
            Typed::Keep { mine } => {
                let split = self.edits.texts.by_session(session).filter(|editor| editor.theirs.is_some());
                if let Some(id) = split.and_then(|editor| editor.id()).map(str::to_owned) {
                    self.keep_text(&id, mine, window, cx);
                }
                self.leave_typed(true);
            }
        }
    }

    /// Returns whether a command of the app's menu is for what is typed.
    pub(super) fn text_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(editor) = &mut self.edits.texts.open else { return false };
        match action {
            Action::Undo | Action::Redo => editor.step(action == Action::Redo),
            Action::SelectAll => {
                editor.unmark();
                let end = editor.text().len();
                editor.waiting.select(&mut editor.doc, 0, end);
            }
            Action::Copy => {
                let text = editor.doc.input().selected().to_owned();
                if !text.is_empty() {
                    clipboard::write(cx, text).detach();
                }
            }
            Action::Paste => {
                let session = editor.session;
                self.paste_text(session, cx);
            }
            _ => return false,
        }
        window.notify_text_input_changed(&self.keyboard);
        cx.notify();
        true
    }

    fn paste_text(&mut self, session: u64, cx: &mut Context<Self>) {
        let Some(editor) = self.edits.texts.by_session(session) else { return };
        let id = editor.paste();
        let pasted = clipboard::text(cx, session, id);
        cx.spawn(async move |this, cx| {
            let pasted = pasted.await;
            let _ = this.update(cx, |viewer, cx| {
                if let Some(editor) = viewer.edits.texts.by_session(session) {
                    let notice = editor.pasted(id, pasted);
                    viewer.warn_text(notice);
                    cx.notify();
                }
            });
        }).detach();
    }

    fn warn_text(&mut self, notice: Option<String>) {
        if let Some(notice) = notice {
            self.edits.notice = Some(notice.into());
        }
    }

    /// Settles what was typed in the object `id` and what someone else wrote there: one of them stays, and
    /// undo brings the user's own back.
    fn keep_text(&mut self, id: &str, mine: bool, window: &mut Window, cx: &mut Context<Self>) {
        let texts = &mut self.edits.texts;
        if mine {
            if let Some(editor) = texts.all().find(|editor| editor.id() == Some(id)) {
                editor.keep_mine();
            }
        } else {
            let editor = if texts.typing(id).is_some() {
                texts.open.take()
            } else {
                texts.left.iter().position(|editor| editor.id() == Some(id)).map(|index| texts.left.remove(index))
            };
            if let Some(editor) = editor {
                self.edits.let_go_text(editor);
                self.edits.notice = Some(if cfg!(target_os = "macos") { "Kept theirs. ⌘Z brings yours back." } else { "Kept theirs. Ctrl+Z brings yours back." }.into());
                self.latch_key();
            }
        }
        self.keyboard.focus(window, cx);
        cx.notify();
    }

    // --- The pointer ---

    /// A press on the board, before anything else there takes it. Returns whether it is for a text: it puts
    /// the caret, ticks a task, or opens what it is on.
    pub(super) fn text_press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.edits.texts.pressed = None;
        let Some(board) = self.scene.as_ref().filter(|_| !self.space_down) else { return false };
        let (position, clicks) = (xy(event.position), event.click_count);
        let members = self.active_group(board).map(BoardObject::members);
        let selecting = self.tool == Tool::Select;
        let hit = self.arrow_at(board, position).filter(|_| selecting).or_else(|| {
            Self::object_at(board, self.camera, CanvasHit::Select { shapes: true }, self.edits.preview(), position, members)
        }).cloned();
        if let Some(editor) = &mut self.edits.texts.open {
            let over = editor.loose() || hit.as_ref().map(|object| object.id.as_str()) == editor.id();
            if selecting && over && let Some(page) = editor.laid.as_ref().map(|laid| laid.page.clone())
                && page.contains(event.position)
            {
                editor.press(page.index(event.position), clicks, event.modifiers.shift);
                self.drag = Some(Drag::Text(position));
                window.notify_text_input_changed(&self.keyboard);
                cx.notify();
                return true;
            }
            if over && !editor.loose() {
                return false;
            }
            self.leave_text();
            cx.notify();
        }
        let Some(object) = hit.filter(|_| {
            selecting && !event.modifiers.shift && matches!(self.answering.keys(), Keys::Browse) && self.edit_scene().is_some()
        }) else { return false };
        // Several tiles move together, by any part of theirs, also right after the click that added the last one.
        let selected = self.selection.contains(&object.id);
        let clicks = if selected && self.selection.len() > 1 { 0 } else { clicks };
        if object.kind != Kind::Note {
            if clicks != 2 || !matches!(Subject::of(&object), Some(Subject::Shape(_) | Subject::Arrow)) || !self.edit_text(&object, None, window, cx) {
                return false;
            }
            self.lay_out_texts(window);
            if let Some(editor) = &mut self.edits.texts.open && let Some(laid) = &editor.laid {
                let at = laid.page.index(event.position);
                editor.press(at, 1, false);
            }
            return true;
        }
        let shown = self.edits.preview().map_or(object.frame, |gesture| gesture.shown(&object, object.frame));
        let Some(layout) = NoteLayout::new(self.camera.screen_frame(shown), self.camera.zoom(), object.content_zoom)
            .filter(|layout| layout.rows.contains(position)) else { return false };
        match self.notes.hit(&object, layout, position, window) {
            Some(Hit::Task(at)) => {
                self.tick_task(&object, at);
                cx.notify();
                true
            }
            Some(Hit::Text(at, y)) => {
                // The row under the pointer stays where it is.
                let spot = Spot { id: object.id.clone(), at, y };
                if clicks == 2 && self.edit_text(&object, Some(spot.clone()), window, cx) {
                    if let Some(editor) = &mut self.edits.texts.open {
                        editor.press(at.min(editor.text().len()), 2, false);
                        editor.pressed = editor.pressed.map(|(at, _)| (at, 2));
                    }
                    self.drag = Some(Drag::Text(position));
                    return true;
                }
                if clicks == 1 {
                    self.edits.texts.pressed = Some(spot);
                }
                false
            }
            None => false,
        }
    }

    /// The press on the text of a note was no drag: it is typed in there.
    pub(super) fn text_click(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(spot) = self.edits.texts.pressed.take()
            && let Some(object) = self.edit_scene().and_then(|scene| scene.object(&spot.id)).cloned()
        {
            self.edit_text(&object, Some(spot), window, cx);
        }
    }

    /// The press on the text of a note became a drag, now at `at`: it selects text there, or takes the note
    /// along where that is too small to read.
    pub(super) fn text_select(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(spot) = self.edits.texts.pressed.take().filter(|_| self.camera.zoom() >= super::BODY_ZOOM) else { return };
        let Some(object) = self.edit_scene().and_then(|scene| scene.object(&spot.id)).cloned() else { return };
        self.drag = None;
        let from = spot.at;
        if self.edit_text(&object, Some(spot), window, cx) {
            self.lay_out_texts(window);
            if let Some(editor) = &mut self.edits.texts.open {
                editor.press(from.min(editor.text().len()), 1, false);
                editor.drag(at);
            }
            self.drag = Some(Drag::Text(xy(at)));
            self.acknowledge_selection(false, cx);
        }
    }

    pub(super) fn text_drag(&mut self, at: Point<Pixels>) {
        if let Some(editor) = &mut self.edits.texts.open {
            editor.drag(at);
        }
    }

    fn tick_task(&mut self, object: &BoardObject, at: usize) {
        let left = &mut self.edits.texts.left;
        let editor = match left.iter().position(|editor| editor.id() == Some(&object.id)) {
            Some(index) => Some(left.remove(index)),
            None => NoteEditor::edit(object, self.notes.markdown(object)),
        };
        let Some(mut editor) = editor else { return };
        if editor.session == 0 {
            editor.session = self.answering.stretch();
        }
        editor.step = None;
        editor.tick(at);
        self.edits.leave_text(editor);
    }

    // --- The board ---

    /// Lays out what is typed, and what was typed and has no tile yet, where the board shows it now.
    pub(super) fn lay_out_texts(&mut self, window: &Window) {
        let (chrome, camera) = (self.chrome_text(), self.camera);
        let preview = self.edits.preview_with(self.drag.as_ref());
        let texts = &self.edits.texts;
        let find = |editor: &NoteEditor| self.scene.as_ref()?.object(editor.id()?);
        let frames: Vec<_> = texts.open.iter().chain(&texts.left).map(|editor| {
            let frame = find(editor).map_or(editor.frame, |object| {
                preview.map_or(object.frame, |gesture| gesture.shown(object, object.frame))
            });
            camera.screen_frame(frame)
        }).collect();
        let mut typing = texts.open.is_some();
        for (editor, frame) in self.edits.texts.all().zip(frames) {
            if std::mem::take(&mut typing) || editor.loose() {
                let object = self.scene.as_ref().zip(editor.id()).and_then(|(scene, id)| scene.object(id));
                editor.lay_out(object, frame, camera.zoom(), chrome, window);
            }
        }
    }

    /// Whether the object `id` is typed in.
    pub(super) fn types_in(&self, id: &str) -> bool {
        self.edits.texts.typing(id).is_some()
    }

    /// How far down the text of the note `id` starts, for the bar over it.
    pub(super) fn text_bar(&self, id: &str) -> f64 {
        if self.edits.texts.left(id).is_some_and(|editor| editor.theirs.is_some()) { BAR } else { 0. }
    }

    /// What shows of a text over its object, which is at `frame` on screen.
    pub(super) fn text_overlay(&self, id: &str, frame: Frame, cx: &Context<Self>) -> Option<Div> {
        let zoom = self.camera.zoom();
        if !titled(frame, zoom) && zoom < BODY_ZOOM {
            return None;
        }
        let texts = &self.edits.texts;
        let (editor, typing) = texts.typing(id).map(|editor| (editor, true)).or_else(|| Some((texts.left(id)?, false)))?;
        editor.overlay(typing, frame, zoom, editable(&self.availability, &self.scene).is_some(), self.chrome_text(), cx)
    }

    /// The `frame` that an object has with what is typed in it.
    pub(super) fn text_frame(&self, id: &str, frame: Frame) -> Frame {
        let texts = &self.edits.texts;
        texts.typing(id).or_else(|| texts.left(id)).map_or(frame, |editor| editor.boxed(frame))
    }

    /// The texts that are typed where the board has nothing yet.
    pub(super) fn loose_texts(&self, cx: &Context<Self>) -> Vec<Div> {
        let texts = &self.edits.texts;
        let live = editable(&self.availability, &self.scene).is_some();
        let on_board = |editor: &NoteEditor| self.scene.as_ref().zip(editor.id()).is_some_and(|(scene, id)| scene.object(id).is_some());
        texts.open.iter().map(|editor| (editor, true)).chain(texts.left.iter().map(|editor| (editor, false)))
            .filter(|(editor, _)| !on_board(editor))
            .filter_map(|(editor, typing)| {
                let frame = self.camera.screen_frame(editor.boxed(editor.frame));
                editor.overlay(typing, frame, self.camera.zoom(), live, self.chrome_text(), cx)
            }).collect()
    }

    /// Reads the notes whole that the board lists only the start of.
    pub(super) fn read_texts(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (Some(scene), Some(host)) = (editable(&self.availability, &self.scene), &self.host) else { return };
        let (link, epoch) = (self.link, scene.epoch);
        for editor in self.edits.texts.all().filter(|editor| editor.read == Read::Wanted) {
            let Some(id) = editor.id().map(str::to_owned) else { continue };
            editor.read = Read::Reading;
            let (session, host) = (editor.session, host.clone());
            cx.spawn_in(window, async move |this, cx| {
                let read = host.note(epoch, id).await;
                let _ = this.update_in(cx, |viewer, window, cx| {
                    if viewer.link != link || viewer.scene.as_ref().is_none_or(|scene| scene.epoch != epoch) {
                        return;
                    }
                    let Some(editor) = viewer.edits.texts.by_session(session).filter(|editor| editor.read == Read::Reading) else { return };
                    editor.read(read);
                    if !editor.whole && viewer.types_open(session) {
                        viewer.edits.texts.open = None;
                        viewer.edits.notice = Some("The note could not be read whole.".into());
                    }
                    viewer.type_early_text(session, window, cx);
                    cx.notify();
                });
            }).detach();
        }
    }

    fn types_open(&self, session: u64) -> bool {
        self.edits.texts.open.as_ref().is_some_and(|editor| editor.session == session)
    }

    /// Writes what is typed as the window, or the tab of its board, goes.
    pub(super) fn write_last_texts(&mut self) -> Option<impl Future<Output = ()> + Send + use<>> {
        self.leave_text();
        let (scene, live) = (self.scene.as_ref()?, self.live.as_ref()?);
        self.edits.write_last(live.link().clone(), scene)
    }

    /// Selection and editor effects of an edit's verdict.
    pub(super) fn finish_edit(&mut self, finished: Finished) {
        match finished {
            Finished::Grouped(id) | Finished::Browser(id) | Finished::Code(id) | Finished::Changes(id)
            | Finished::Editor(id) | Finished::Terminal(id) => self.selection.select(&id),
            Finished::Drawn(id) if self.tool == super::Tool::Select => self.selection.select(&id),
            Finished::Drawn(_) => {}
            Finished::GoToCode(outcome) => self.finish_go_to_code(outcome),
            Finished::Pasted { ids, group, .. } => {
                if self.entered_group == group {
                    self.selection.replace(ids.iter().map(String::as_str));
                }
            }
            Finished::Ungrouped(members) => {
                self.selection = members;
                if let Some(scene) = &self.scene {
                    self.selection.install(scene);
                }
            }
            Finished::Edit | Finished::Closed(_) | Finished::Ends { .. } => {}
            Finished::Typed(id) => self.selection.select(&id),
        }
        // The board can show what was made before the host says so.
        if let Some(scene) = &self.scene {
            self.edits.texts.observe(scene);
        }
        self.reconcile_group_selection();
    }
}

impl Viewer {
    /// The field that has the keys, if one does, and what an input method composes in it.
    fn typing_field(&self) -> Option<(&TextInput, &Composition)> {
        if let Some(dialog) = self.browsers.dialog() {
            let prompt = dialog.prompt()?;
            Some((&prompt.input, &prompt.composition))
        } else if let Some(sheet) = &self.connection.sheet {
            sheet.input()
        } else if let Some(switcher) = &self.switcher {
            Some((switcher.filter(), switcher.composition()))
        } else if self.composer_owns_input() {
            Some((self.composer.input(), self.composer.composition()))
        } else if let Some(find) = &self.find {
            Some((find.query(), find.composition()))
        } else if let Some(editor) = &self.edits.texts.open {
            Some((editor.doc.input(), &editor.composition))
        } else if self.inspector.is_none() {
            Some((self.answering.typing_note()?, self.answering.composition()))
        } else {
            None
        }
    }

    /// The field that has the keys as the platform sees it, with what an input method composes
    /// in place of what it replaces once it commits.
    fn input_text(&self) -> Option<Cow<'_, str>> {
        let (input, composition) = self.typing_field()?;
        Some(composition.visible(input))
    }

    /// The input method stopped composing in a dialog's field, or in an answer's note: what it
    /// composed stays if `accept`, or else goes. Returns whether what shows changed.
    fn uncompose(&mut self, accept: bool) -> bool {
        if let Some(dialog) = self.browsers.dialog_mut() {
            dialog.prompt_mut().is_some_and(|prompt| prompt.uncompose(accept))
        } else if let Some(sheet) = &mut self.connection.sheet {
            sheet.uncompose(accept)
        } else if self.composer_owns_input() {
            self.composer.uncompose(accept)
        } else if self.switcher.is_some() {
            self.switcher_uncompose(accept)
        } else if self.find.is_some() {
            self.find_uncompose(accept)
        } else if let Some(editor) = &mut self.edits.texts.open {
            if accept { editor.accept() } else { editor.unmark() }
        } else if self.inspector.is_none() && self.answering.unmark_text(accept) {
            if let Some(id) = &self.drawer_cursor {
                self.reveal(id);
            }
            true
        } else {
            false
        }
    }
}

impl EntityInputHandler for Viewer {
    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        if let Some(dialog) = self.browsers.dialog() {
            dialog.prompt().is_some()
        } else if let Some(sheet) = &self.connection.sheet {
            sheet.input().is_some()
        } else if self.composer_owns_input() {
            true
        } else {
            self.switcher.is_some()
                || self.find.is_some()
                || self.edits.texts.open.as_ref().is_some_and(|editor| editor.whole)
                || (self.inspector.is_none() && self.answering.typing_note().is_some())
        }
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        if let Some(prompt) = self.browsers.dialog().and_then(super::browser_dialog::PageDialog::prompt)
            && prompt.secret
        {
            let units = prompt.composition.units(&prompt.input);
            let start = range.start.min(units);
            let end = range.end.clamp(start, units);
            *adjusted = Some(start..end);
            return Some(text_input::bullets(end - start));
        }
        let text = self.input_text()?;
        let bytes = utf16_bytes(&text, range);
        let start = text[..bytes.start].encode_utf16().count();
        let slice = &text[bytes];
        *adjusted = Some(start..start + slice.encode_utf16().count());
        Some(slice.to_owned())
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if !ignore_disabled && !self.accepts_text_input(window, cx) {
            return None;
        }
        let (input, composition) = self.typing_field()?;
        // While an input method composes, its caret, or the selection it makes, is in what it
        // composes: by default at its end.
        if let Some(range) = composition.selected(input) {
            return Some(UTF16Selection {
                range,
                reversed: false,
            });
        }
        let units = |at: usize| input.text()[..at].encode_utf16().count();
        let selection = input.selection();
        Some(UTF16Selection {
            range: units(selection.start)..units(selection.end),
            reversed: input.reversed(),
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let (input, composition) = self.typing_field()?;
        composition.range(input)
    }

    /// AppKit accepts marked text when unmarking; other platforms cancel it outside page prompts.
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let accept = cfg!(target_os = "macos");
        let changed = if self.browsers.dialog().is_some() {
            // X11 can unmark before dispatching the OK click.
            self.uncompose(true)
        } else {
            self.uncompose(accept)
        };
        if changed {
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
        let modifiers = window.modifiers();
        let changed = if let Some(dialog) = self.browsers.dialog_mut() {
            dialog.prompt_mut().is_some_and(|prompt| {
                if text_input::chorded(modifiers) { prompt.uncompose(false) } else { prompt.commit(range, text) }
            })
        } else if self.composer_owns_input() {
            if text_input::chorded(modifiers) {
                self.composer.uncompose(false)
            } else {
                self.composer.commit_text(range, text)
            }
        } else if text_input::chorded(modifiers) {
            // What a dead key composed goes, as the editor's does, and the field keeps what it
            // selects for the chord.
            self.uncompose(false)
        } else if let Some(sheet) = &mut self.connection.sheet {
            sheet.type_text(range, text)
        } else if self.switcher.is_some() {
            self.switcher_text(range, text)
        } else if self.find.is_some() {
            self.find_text(range, text)
        } else if let Some(editor) = &mut self.edits.texts.open {
            let changed = editor.whole && editor.commit(range, text);
            self.show_text(window);
            changed
        } else if self.inspector.is_none() && self.answering.commit_text(range, text) {
            if let Some(id) = &self.drawer_cursor {
                self.reveal(id);
            }
            true
        } else {
            false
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
        let changed = if let Some(dialog) = self.browsers.dialog_mut() {
            dialog
                .prompt_mut()
                .is_some_and(|prompt| prompt.mark(range, text, selected))
        } else if self.composer_owns_input() {
            self.composer.compose(range, text, selected)
        } else if let Some(sheet) = &mut self.connection.sheet {
            sheet.compose(range, text, selected)
        } else if self.switcher.is_some() {
            self.switcher_compose(range, text, selected)
        } else if self.find.is_some() {
            self.find_compose(range, text, selected)
        } else if let Some(editor) = &mut self.edits.texts.open {
            editor.whole && editor.mark(range, text, selected)
        } else {
            self.inspector.is_none() && self.answering.mark_text(range, text, selected)
        };
        if changed {
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // An input method shows its choices by the caret.
        let caret = self.edits.texts.open.as_ref().filter(|_| self.dialogs().iter().all(|open| !open)).and_then(|editor| {
            let text = editor.composition.visible(editor.doc.input());
            editor.laid.as_ref()?.page.bounds(utf16_bytes(&text, range).start)
        });
        Some(caret.unwrap_or(bounds))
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

pub(super) fn input_handler(cx: &Context<Viewer>) -> impl IntoElement {
    let viewer = cx.entity();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            let focus = viewer.read(cx).keyboard.clone();
            window.handle_input(&focus, ElementInputHandler::new(bounds, viewer), cx);
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}


#[cfg(test)]
mod tests {
    use super::super::canvas_edit::Edits;
    use super::*;
    use serde_json::{Value, json};

    fn scene(epoch: u64, objects: &[Value]) -> Scene {
        let snapshot = json!({"board": "brd_notes", "root": "/notes", "revision": 1, "opening": "o1", "objects": objects});
        let mut scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        scene.epoch = epoch;
        scene
    }

    fn note(rev: u64, markdown: &str) -> Value {
        json!({
            "id": "obj_note", "type": "note", "z": 1, "rev": rev,
            "frame": {"x": 10, "y": 20, "w": 280, "h": 160}, "props": {"markdown": markdown}
        })
    }

    fn shape(kind: &str, text: &str) -> Value {
        json!({
            "id": "obj_shape", "type": "shape", "z": 1, "rev": 3,
            "frame": {"x": 0, "y": 0, "w": 280, "h": 160}, "props": {"kind": kind, "text": text}
        })
    }

    fn stroke(chord: &'static str) -> Keystroke {
        let mut stroke = Keystroke::parse(chord).unwrap();
        let m = stroke.modifiers;
        if !(m.control || m.platform) {
            match stroke.key.as_str() {
                "space" => stroke.key_char = Some(" ".into()),
                key if key.chars().count() == 1 => stroke.key_char = Some(key.into()),
                _ => {}
            }
        }
        stroke
    }

    impl NoteEditor {
        fn types(&mut self, text: &str) {
            assert!(self.commit(None, text));
        }

        fn press_keys(&mut self, chords: &[&'static str]) {
            for chord in chords {
                let stroke = stroke(chord);
                if self.key(&stroke, false) == Typed::Input {
                    self.commit(None, stroke.key_char.as_deref().unwrap());
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_note_or_a_title_shows_only_what_is_typed_from_the_first_letter() {
        use super::super::tests::{press_viewer_key, with_keyboard_board};

        with_keyboard_board(json!([
            {"id": "obj_note", "type": "note", "rev": 1, "z": 0,
             "frame": {"x": 40, "y": 40, "w": 300, "h": 190}, "props": {"markdown": ""}},
            {"id": "obj_group", "type": "group", "rev": 1, "z": 1,
             "frame": {"x": 20, "y": 0, "w": 340, "h": 250}, "props": {"title": "Group", "members": ["obj_note"]}},
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let [note, group] = ["obj_note", "obj_group"].map(|id| viewer.scene.as_ref().unwrap().object(id).unwrap().clone());
                assert!(viewer.tile_notice(&note, None).is_some());
                assert!(viewer.edit_text(&note, None, window, cx));
                assert!(viewer.tile_notice(&note, None).is_none());
                press_viewer_key(viewer, window, cx, "escape");

                let grouped = EditAction::Batch { rev: 1, edit: BatchEdit::Group { members: vec!["obj_note".into()] } };
                viewer.edits.texts.fresh = Fresh::of(1, &grouped);
                viewer.edits.texts.made(1, "obj_group");
                assert!(viewer.label_fresh(&stroke("d"), window, cx));
                assert_eq!(viewer.edits.texts.open.as_ref().unwrap().text(), "d");
                assert_eq!(viewer.edits.texts.labeled(&group).unwrap().title(), " ");
            }).unwrap();
        });
    }

    /// The edits of a board that shows `scene`, with its only object typed in.
    fn typing(scene: &Scene) -> Edits {
        let mut edits = Edits::default();
        edits.texts.open = NoteEditor::edit(scene.on_board().next().unwrap(), None);
        edits
    }

    fn open(edits: &mut Edits) -> &mut NoteEditor {
        edits.texts.open.as_mut().unwrap()
    }

    fn leave(edits: &mut Edits) {
        let editor = edits.texts.open.take().unwrap();
        edits.leave_text(editor);
    }

    fn markdown(edit: &easl_desktop::Edit) -> (u64, &str) {
        match &edit.action {
            EditAction::Note { id, rev, title: None, markdown: Some(text) } if id == "obj_note" => (*rev, text),
            action => panic!("{action:?}"),
        }
    }

    fn refusal(code: &str) -> TransportError {
        TransportError::Server { code: code.into(), message: "no".into() }
    }

    #[test]
    fn what_is_typed_goes_to_the_host_once_it_is_left_as_one_step_to_undo() {
        let board = scene(7, &[note(4, "one")]);
        let mut edits = typing(&board);
        open(&mut edits).press_keys(&["space", "t", "w", "o", "enter", "enter", "left", "x"]);
        assert!(edits.next_queued_edit(&board).is_none(), "not while it has the keys");
        leave(&mut edits);
        let edit = edits.next_queued_edit(&board).unwrap();
        assert_eq!(markdown(&edit), (4, "one two\nx\n"));
        edits.queue_replay(Replay::Undo);
        assert!(edits.next_queued_edit(&board).is_none(), "the undo waits for it");
        edits.finish(Ok(EditOutcome::Updated));
        let undo = edits.next_queued_edit(&board).unwrap();
        assert_eq!((undo.action, undo.step), (EditAction::Undo, edit.step));
        assert_eq!(edits.texts.draft("obj_note").map(|draft| draft.0), Some("one two\nx\n"), "shown until the board has it");
        edits.finish(Ok(EditOutcome::Replayed { step: Some(edit.step), pushed: true, retired: false, kept: false }));
        assert!(edits.next_queued_edit(&scene(7, &[note(5, "one two\nx\n")])).is_none());
        assert!(edits.texts.left.is_empty());
    }

    #[test]
    fn the_last_texts_of_two_windows_are_steps_of_their_own() {
        let board = scene(7, &[note(4, "one")]);
        let last = |text: &'static str| {
            let mut edits = typing(&board);
            open(&mut edits).press_keys(&["x"]);
            leave(&mut edits);
            let sent = edits.next_queued_edit(&board).unwrap();
            edits.finish(Ok(EditOutcome::Updated));
            edits.texts.open = NoteEditor::edit(board.on_board().next().unwrap(), None);
            open(&mut edits).press_keys(&[text]);
            leave(&mut edits);
            let [last] = <[_; 1]>::try_from(edits.last_texts(&board)).unwrap();
            assert!(last.viewer == sent.viewer && last.step > sent.step, "{last:?} after {sent:?}");
            last
        };
        assert_ne!(last("a").viewer, last("b").viewer);
    }

    #[test]
    fn a_text_left_as_it_was_writes_nothing() {
        let board = scene(7, &[note(4, "one")]);
        let mut edits = typing(&board);
        open(&mut edits).press_keys(&["x", "backspace"]);
        leave(&mut edits);
        assert!(edits.next_queued_edit(&board).is_none());
        assert!(edits.texts.left.is_empty());
    }

    #[test]
    fn a_move_or_a_drag_meanwhile_is_no_conflict() {
        let board = scene(7, &[note(4, "one")]);
        let mut edits = typing(&board);
        open(&mut edits).types("!");
        leave(&mut edits);
        edits.texts.held = true;
        assert!(edits.next_queued_edit(&board).is_none(), "a drag that began first ends first");
        edits.texts.held = false;
        let mut moved = note(5, "one");
        moved["frame"]["x"] = json!(500);
        assert_eq!(markdown(&edits.next_queued_edit(&scene(7, &[moved])).unwrap()), (5, "one!"));
    }

    #[test]
    fn a_text_without_changes_follows_the_host() {
        let mut edits = typing(&scene(7, &[note(4, "one")]));
        edits.install(&scene(7, &[note(5, "one two")]));
        assert_eq!(open(&mut edits).text(), "one two");
        open(&mut edits).types("!");
        leave(&mut edits);
        let edit = edits.next_queued_edit(&scene(7, &[note(5, "one two")])).unwrap();
        assert_eq!(markdown(&edit).0, 5);
    }

    #[test]
    fn what_someone_else_wrote_meanwhile_and_what_was_typed_both_stay_until_the_user_chooses() {
        for mine in [true, false] {
            let mut edits = typing(&scene(7, &[note(4, "one")]));
            open(&mut edits).types(" mine");
            let theirs = scene(7, &[note(6, "one theirs")]);
            edits.install(&theirs);
            assert_eq!(open(&mut edits).text(), "one mine");
            leave(&mut edits);
            assert!(edits.next_queued_edit(&theirs).is_none());
            assert_eq!(edits.texts.draft("obj_note").map(|draft| draft.0), Some("one mine"));
            if mine {
                edits.texts.left[0].keep_mine();
                assert_eq!(markdown(&edits.next_queued_edit(&theirs).unwrap()), (6, "one mine"));
                continue;
            }
            let editor = edits.texts.left.remove(0);
            edits.let_go_text(editor);
            assert!(edits.next_queued_edit(&theirs).is_none() && edits.texts.draft("obj_note").is_none());
            edits.queue_replay(Replay::Undo);
            assert!(edits.next_queued_edit(&theirs).is_none());
            assert_eq!(edits.texts.draft("obj_note").map(|draft| draft.0), Some("one mine"), "undo brings it back");
        }
    }

    #[test]
    fn a_write_that_the_host_refuses_as_stale_waits_for_what_it_has_now() {
        let board = scene(7, &[note(4, "one")]);
        let mut edits = typing(&board);
        open(&mut edits).types("!");
        leave(&mut edits);
        edits.next_queued_edit(&board).unwrap();
        edits.finish(Err(refusal("conflict")));
        assert!(edits.next_queued_edit(&board).is_none());
        assert_eq!(markdown(&edits.next_queued_edit(&scene(7, &[note(5, "one")])).unwrap()), (5, "one!"));
        edits.finish(Err(refusal("too_large")));
        assert!(edits.next_queued_edit(&scene(7, &[note(5, "one")])).is_none());
        assert!(edits.texts.left[0].refused.is_some(), "it says why, and keeps the text");
    }

    #[test]
    fn a_new_note_and_what_is_typed_in_it_are_one_step_and_an_empty_one_leaves_none() {
        for text in ["hello", "  "] {
            let mut edits = Edits::default();
            let mut editor = NoteEditor::new(Subject::Note, None, Frame { x: 10., y: 20., w: 280., h: 160. });
            editor.new = true;
            edits.texts.open = Some(editor);
            let made = edits.make_text(7).unwrap();
            assert!(matches!(&made.action, EditAction::CreateNote { markdown, .. } if markdown.is_empty()));
            open(&mut edits).types(text);
            leave(&mut edits);
            edits.finish(Ok(EditOutcome::Created("obj_note".into())));
            assert!(edits.next_queued_edit(&scene(7, &[])).is_none(), "its revision is not known yet");
            let board = scene(7, &[note(1, "")]);
            let next = edits.next_queued_edit(&board).unwrap();
            assert_eq!(next.step, made.step);
            if text == "hello" {
                assert_eq!(markdown(&next), (1, "hello"));
                edits.finish(Ok(EditOutcome::Updated));
                edits.queue_replay(Replay::Undo);
                assert_eq!(edits.next_queued_edit(&scene(7, &[note(2, "hello")])).unwrap().step, made.step);
                edits.finish(Ok(EditOutcome::Replayed { step: Some(made.step), pushed: true, retired: false, kept: false }));
            } else {
                assert_eq!(next.action, EditAction::Delete { id: "obj_note".into() });
                edits.finish(Ok(EditOutcome::Deleted));
                assert!(edits.next_queued_edit(&scene(7, &[])).is_none() && edits.texts.left.is_empty());
            }
            edits.queue_replay(Replay::Undo);
            assert!(edits.next_queued_edit(&scene(7, &[])).is_none());
            assert_eq!(edits.notice.as_deref(), Some("Nothing to undo."));
        }
    }

    #[test]
    fn a_link_that_goes_as_a_text_is_sent_neither_loses_nor_repeats_it() {
        let before = scene(7, &[note(4, "one")]);
        let sent = || {
            let mut edits = typing(&before);
            open(&mut edits).types("!");
            leave(&mut edits);
            edits.next_queued_edit(&before).unwrap();
            edits.reset("Disconnected");
            assert!(edits.notice.is_none());
            edits
        };
        let mut edits = sent();
        assert_eq!(markdown(&edits.next_queued_edit(&scene(8, &[note(4, "one")])).unwrap()), (4, "one!"), "it had not landed");
        let mut edits = sent();
        assert!(edits.next_queued_edit(&scene(8, &[note(5, "one!")])).is_none(), "it had");
        assert!(edits.texts.left.is_empty());

        let mut editor = NoteEditor::new(Subject::Note, None, Frame { x: 10., y: 20., w: 280., h: 160. });
        editor.types("new");
        for (landed, board) in [(true, scene(8, &[note(1, "new")])), (false, scene(8, &[]))] {
            let mut edits = Edits::default();
            let mut editor = NoteEditor::new(Subject::Note, None, Frame { x: 10., y: 20., w: 280., h: 160. });
            editor.types("new");
            edits.leave_text(editor);
            edits.next_queued_edit(&scene(7, &[])).unwrap();
            edits.reset("Disconnected");
            assert_eq!(edits.next_queued_edit(&board).is_none(), landed);
        }
    }

    #[test]
    fn a_note_that_someone_deletes_comes_back_with_what_was_typed_in_it() {
        let board = scene(7, &[note(4, "one")]);
        let mut edits = typing(&board);
        edits.install(&scene(7, &[]));
        assert!(edits.texts.open.is_none(), "nothing was typed");
        let mut edits = typing(&board);
        open(&mut edits).types(" two");
        edits.install(&scene(7, &[]));
        leave(&mut edits);
        let edit = edits.next_queued_edit(&scene(7, &[])).unwrap();
        assert!(matches!(&edit.action, EditAction::CreateNote { frame, markdown, .. } if markdown == "one two" && frame.x == 10.));
    }

    #[test]
    fn a_long_note_is_read_whole_before_it_is_typed_in_and_again_once_it_changes() {
        let long = "word ".repeat(200);
        let listed = |rev, text: &str| scene(7, &[note(rev, &format!("{}…", text.chars().take(400).collect::<String>()))]);
        let read = |rev, text: &str| Ok(NoteText { id: "obj_note".into(), rev, title: String::new(), markdown: text.into() });
        let mut edits = typing(&listed(4, &long));
        let [end, paste] = if cfg!(target_os = "macos") { ["cmd-down", "cmd-v"] } else { ["ctrl-end", "ctrl-v"] };
        for key in ["x", end, paste, "enter", "down"] {
            assert_eq!(open(&mut edits).key(&stroke(key), false), Typed::Early, "{key}: the rest would be lost");
        }
        let close = if cfg!(target_os = "macos") { "cmd-w" } else { "ctrl-w" };
        assert_eq!(open(&mut edits).key(&stroke(close), false), Typed::Pass);
        open(&mut edits).read(read(4, &long));
        open(&mut edits).types("new ");
        leave(&mut edits);
        let changed = listed(5, &long);
        assert!(edits.next_queued_edit(&changed).is_none());
        assert_eq!(edits.texts.left[0].read, Read::Wanted);
        edits.texts.left[0].read(read(5, &long));
        assert_eq!(markdown(&edits.next_queued_edit(&changed).unwrap()), (5, format!("{long}new ").as_str()));

        let mut edits = typing(&listed(4, &long));
        open(&mut edits).read(read(4, &long));
        open(&mut edits).types("new ");
        edits.install(&changed);
        open(&mut edits).read(read(5, &format!("{long}theirs")));
        assert!(open(&mut edits).theirs.is_some(), "a change past what the board lists is seen too");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn what_is_typed_while_a_long_note_is_read_goes_where_it_was_typed() {
        use super::super::tests::with_keyboard_board;

        let press = |viewer: &mut Viewer, key: &'static str, window: &mut Window, cx: &mut Context<Viewer>| {
            let keystroke = Keystroke::parse(key).unwrap().with_simulated_ime();
            let event = KeyDownEvent { native_key_code: None, keystroke, is_held: false, prefer_character_input: false };
            assert!(viewer.text_key(&event, false, window, cx), "{key}");
        };
        let long = "word ".repeat(200);
        let listed = format!("{}…", &long[..400]);
        with_keyboard_board(json!([note(4, &listed)]), move |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                for (spot, keys, leaves, expected) in [
                    (None, &["ctrl-home", "a", "ctrl-end", "b", "enter", "shift-c"][..], false, format!("a{long}b\nC")),
                    (Some(5), &["x", "right", "backspace"][..], true, format!("word x{}", &long[6..])),
                ] {
                    viewer.edits.texts.left.clear();
                    viewer.selection.select("obj_note");
                    let object = viewer.scene.as_ref().unwrap().object("obj_note").unwrap().clone();
                    let spot = spot.map(|at| Spot { id: object.id.clone(), at, y: 0. });
                    assert!(viewer.edit_text(&object, spot, window, cx));
                    let session = viewer.edits.texts.open.as_ref().unwrap().session;
                    for key in keys {
                        press(viewer, key, window, cx);
                    }
                    if leaves {
                        press(viewer, "escape", window, cx);
                        assert!(viewer.edits.texts.open.is_none());
                    }
                    let whole = NoteText { id: object.id.clone(), rev: 4, title: String::new(), markdown: long.clone() };
                    viewer.edits.texts.by_session(session).unwrap().read(Ok(whole));
                    viewer.type_early_text(session, window, cx);
                    assert_eq!(viewer.edits.texts.by_session(session).unwrap().text(), expected);
                    viewer.edits.texts.open = None;
                }
            }).unwrap();
        });
    }

    #[test]
    fn a_paste_that_still_waits_as_the_text_is_left_lands_before_it_is_saved() {
        let board = scene(7, &[note(4, "one")]);
        let mut edits = typing(&board);
        let id = open(&mut edits).paste();
        open(&mut edits).types("!");
        leave(&mut edits);
        assert!(edits.next_queued_edit(&board).is_none());
        assert_eq!(edits.texts.left[0].pasted(id, Some(Pasted::exact(" two".into()))), None);
        assert_eq!(markdown(&edits.next_queued_edit(&board).unwrap()), (4, "one two!"));
    }

    #[test]
    fn a_label_is_written_and_a_text_shape_that_is_emptied_goes() {
        let label = |object: Value, text: &str| {
            let board = scene(7, &[object]);
            let mut edits = typing(&board);
            open(&mut edits).press_keys(&["ctrl-a", "backspace"]);
            if !text.is_empty() {
                open(&mut edits).types(text);
            }
            leave(&mut edits);
            edits.next_queued_edit(&board).unwrap().action
        };
        let group = json!({
            "id": "grp", "type": "group", "z": 1, "rev": 3, "frame": {"x": 0, "y": 0, "w": 280, "h": 160},
            "props": {"title": "Old", "members": []}
        });
        let written = |id: &str, prop, text: &str| EditAction::Label { id: id.into(), rev: 3, frame: None, prop, text: text.into() };
        assert_eq!(label(group, "New"), written("grp", "title", "New"));
        assert_eq!(label(shape("rect", "Old"), "New"), written("obj_shape", "text", "New"));
        assert_eq!(label(shape("rect", "Old"), ""), written("obj_shape", "text", ""));
        assert_eq!(label(shape("text", "Old"), ""), EditAction::Delete { id: "obj_shape".into() });
        assert!(["ink", "star"].iter().all(|kind| !holds_text(scene(7, &[shape(kind, "")]).on_board().next().unwrap())));
    }

    #[test]
    fn letters_are_typed_and_only_the_apps_own_chords_go_on_to_it() {
        let board = scene(7, &[note(4, "one")]);
        let mut edits = typing(&board);
        let editor = open(&mut edits);
        for key in ["n", "h", "q", "e", "1", "/", "space", "-", "shift-a"] {
            assert_eq!(editor.key(&stroke(key), false), Typed::Input, "{key}");
        }
        for key in ["ctrl-k", "ctrl-t", "ctrl-=", "f5", "ctrl-shift-n"] {
            assert_eq!(editor.key(&stroke(key), false), Typed::Pass, "{key}");
        }
        for key in ["ctrl-z", "delete", "ctrl-a", "tab", "enter", "left"] {
            assert_eq!(editor.key(&stroke(key), false), Typed::Changed, "{key}");
        }
        assert_eq!(editor.key(&stroke("escape"), true), Typed::Kept, "held from what it closed before");
        assert_eq!(editor.key(&stroke("escape"), false), Typed::Leave);
        let board = scene(7, &[shape("rect", "one")]);
        let mut edits = typing(&board);
        assert_eq!(open(&mut edits).key(&stroke("shift-enter"), false), Typed::Changed);
        assert_eq!(open(&mut edits).key(&stroke("enter"), false), Typed::Leave);
    }

    #[test]
    fn a_dead_key_shows_where_it_goes_and_escape_takes_it_back_alone() {
        let board = scene(7, &[note(4, "caf")]);
        let mut edits = typing(&board);
        let editor = open(&mut edits);
        assert!(editor.mark(None, "´", None));
        assert_eq!(editor.with_shown(&[], |shown| (shown.text.to_owned(), shown.caret, shown.composed.clone())), ("caf´".into(), 5, 3..5));
        assert_eq!(editor.key(&stroke("escape"), false), Typed::Changed);
        assert_eq!(editor.text(), "caf");
        editor.mark(None, "´", None);
        editor.types("é");
        assert_eq!(editor.text(), "café");
        editor.press_keys(&["ctrl-z"]);
        assert_eq!(editor.text(), "caf");
    }

    #[test]
    fn a_press_selects_a_word_and_a_drag_goes_on_word_by_word() {
        let board = scene(7, &[note(4, "one two three")]);
        let mut edits = typing(&board);
        let editor = open(&mut edits);
        editor.press(5, 2, false);
        assert_eq!(editor.doc.input().selected(), "two");
        editor.press(5, 3, false);
        assert_eq!(editor.doc.input().selected(), "one two three");
        editor.press(4, 1, false);
        editor.press(9, 1, true);
        assert_eq!(editor.doc.input().selected(), "two t");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_click_on_a_note_types_there_and_one_elsewhere_keeps_what_was_typed() {
        use super::super::tests::{viewer_pointer, with_keyboard_board};

        with_keyboard_board(json!([
            {"id": "obj_note", "type": "note", "rev": 1, "z": 0,
             "frame": {"x": 40, "y": 40, "w": 300, "h": 190}, "props": {"markdown": "# Top\n\n- [ ] first\n- [ ] second"}},
        ]), |cx, handle| {
            let at = |down: f64| [100., 40. + TILE_HEADER + super::super::note_style::TOP + down];
            viewer_pointer(handle, cx, at(62.), true);
            handle.update(cx, |viewer, window, cx| {
                assert_eq!(viewer.edits.texts.open.as_ref().map(NoteEditor::text), Some("# Top\n\n- [ ] first\n- [ ] second"));
                viewer.replace_text_in_range(None, "X", window, cx);
                let typed = viewer.edits.texts.open.as_ref().unwrap().text();
                assert!(typed.lines().last().unwrap().contains('X'), "{typed}");
            }).unwrap();
            viewer_pointer(handle, cx, [600., 400.], true);
            handle.update(cx, |viewer, _, _| {
                assert!(viewer.edits.texts.open.is_none() && viewer.selection.len() == 0);
                assert!(viewer.edits.texts.draft("obj_note").unwrap().0.contains('X'));
            }).unwrap();
            handle.update(cx, |viewer, window, cx| {
                viewer.selection.select("obj_note");
                viewer.close_tiles(true, window, cx);
                assert_eq!(viewer.edits.texts.closing, Some(true), "the tile goes once its text is saved");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_press_right_after_the_shift_click_that_adds_a_note_or_a_shape_moves_all_that_is_selected() {
        use super::super::tests::with_keyboard_board;
        use gpui::{Modifiers, MouseButton, MouseUpEvent, point};

        let tile = |id: &str, kind: &str, x: u32, props: serde_json::Value| json!({
            "id": id, "type": kind, "rev": 1, "z": 0, "frame": {"x": x, "y": 40, "w": 200, "h": 190}, "props": props,
        });
        with_keyboard_board(json!([
            tile("obj_one", "note", 40, json!({"markdown": "One two three"})),
            tile("obj_two", "note", 280, json!({"markdown": "Four five six"})),
            tile("obj_box", "shape", 520, json!({"kind": "rect", "text": "Seven", "fill": "solid"})),
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let mut click = |viewer: &mut Viewer, x: f64, modifiers, click_count| {
                    let at = [x, 40. + TILE_HEADER + 20.];
                    let position = point(pixels(at[0]), pixels(at[1]));
                    viewer.press_board(&MouseDownEvent { button: MouseButton::Left, position, modifiers, click_count, first_mouse: false }, at, window, cx);
                    let moves = matches!(viewer.drag, Some(Drag::Object(_)));
                    let mut up = MouseUpEvent { button: MouseButton::Left, position, modifiers, click_count };
                    up.position.x += px(if click_count == 2 { 30. } else { 0. });
                    viewer.release_drag(&up, window, cx);
                    (moves, viewer.edits.texts.open.is_some(), viewer.selection.len())
                };
                click(viewer, 60., Modifiers::default(), 1);
                for (x, several) in [(300., 2), (600., 3)] {
                    assert_eq!(click(viewer, x, Modifiers::shift(), 1), (false, false, several));
                    assert_eq!(click(viewer, x, Modifiers::default(), 2), (true, false, several));
                    viewer.edits = Default::default();
                }
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_apps_chords_act_while_a_note_is_typed_and_the_box_of_a_text_follows_it() {
        use super::super::tests::{press_viewer_key, with_keyboard_board};

        with_keyboard_board(json!([
            {"id": "obj_text", "type": "shape", "rev": 1, "z": 0,
             "frame": {"x": 40, "y": 40, "w": 500, "h": 26}, "props": {"kind": "text", "text": "One"}},
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.selection.select("obj_text");
                viewer.edit_selected(window, cx);
                press_viewer_key(viewer, window, cx, "shift-enter");
                viewer.replace_text_in_range(None, "two", window, cx);
                press_viewer_key(viewer, window, cx, "ctrl-n");
                assert_eq!(viewer.edits.texts.open.as_ref().map(|editor| editor.text().to_owned()), Some(String::new()));
                assert_eq!(viewer.edits.texts.left[0].action(), Some(EditAction::Label {
                    id: "obj_text".into(), rev: 1, prop: "text", text: "One\ntwo".into(),
                    frame: Some(Frame { x: 40., y: 40., w: 500., h: 50. }),
                }));
            }).unwrap();
        });
    }
}
