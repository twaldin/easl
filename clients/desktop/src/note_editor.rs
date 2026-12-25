//! The note editor: a new note's title and text, a note's own, a group's title, or the text of a
//! rectangle, an ellipse or a text shape, typed in a dialog over the board. It writes nothing until
//! Save, which sends one undoable step, and Esc leaves it without writing. The host lists only the
//! start of a long note, so the editor reads such a note whole first, with `object.get`, and again
//! once the host changes it, before Save goes over it.

use super::canvas_edit::{Finished, saved};
use super::nav_history::pan_to;
use super::{Availability, ChromeTextSize, Viewer, chrome_heading, editable, modal};
use crate::answering::{NOTE_BYTES, Pasted, View, byte_size};
use crate::clipboard;
use crate::palette::{ERROR, FOCUS_RING, HAIRLINE, INK, MUTED, RAISED, STALE, TILE, drawing_color, rgb};
use crate::text_input::{
    self, Commit, Composing, Composition, Edit, Heard, Kept, Key, LINE, LINES, TextInput, Waiting,
    utf16_bytes,
};
use easl_desktop::{
    BoardObject, Drawing, DrawingColor, DrawingStyle, EditAction, EditOutcome, Frame, Kind,
    NoteText, Scene, ShapeKind, TransportError,
};
use gpui::{
    Bounds, ClipboardItem, Context, CursorStyle, Div, ElementInputHandler, EntityInputHandler,
    Keystroke, MouseButton, MouseDownEvent, Pixels, Point, SharedString, UTF16Selection, Window,
    canvas, div, prelude::*, px, };
use std::borrow::Cow;
use std::ops::Range;

/// A new note's size, in board units.
const NEW_NOTE: [f64; 2] = [280., 160.];
const GONE: &str = "Gone from the host. Esc discards your text.";
const CHANGED: &str = "Changed on the host. Save again to replace it with your text.";
/// A long note that changed on the host: the editor reads it whole again.
const REREAD: &str = "The note changed on the host: reading it again.";

/// `key` with Ctrl, or Cmd on macOS, and no other modifier.
fn command(stroke: &Keystroke, key: &str) -> bool {
    let m = stroke.modifiers;
    stroke.key == key && m.control != m.platform && !m.alt && !m.shift && !m.function
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Title,
    Text,
}

/// What the editor writes: a note's title and text, a group's title, or a shape's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Subject {
    Note,
    Group,
    Shape,
}

/// Whether the editor writes `object`'s text.
pub(super) fn holds_text(object: &BoardObject) -> bool {
    Subject::of(object).is_some()
}

impl Subject {
    /// The editor writes notes, groups, and shapes with a supported text-bearing wire kind.
    fn of(object: &BoardObject) -> Option<Self> {
        match object.kind {
            Kind::Note => Some(Self::Note),
            Kind::Group => Some(Self::Group),
            Kind::Shape
                if matches!(
                    object.shape()?.kind,
                    ShapeKind::Rect | ShapeKind::Ellipse | ShapeKind::Text
                ) =>
            {
                Some(Self::Shape)
            }
            _ => None,
        }
    }

    /// The fields it shows, in order.
    fn fields(self) -> &'static [Field] {
        match self {
            Self::Note => &[Field::Title, Field::Text],
            Self::Group => &[Field::Title],
            Self::Shape => &[Field::Text],
        }
    }

    /// What it holds, as the editor says when a key or a paste would take it past that.
    fn noun(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Group => "group title",
            Self::Shape => "shape's text",
        }
    }
}

/// A read of the whole note, with `object.get`: wanted, until the viewer starts it, then on its way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    Idle,
    Wanted,
    Reading(View),
}

/// The object as the editor last took it from the board: what Save writes over.
#[derive(Debug, PartialEq, Eq)]
struct Base {
    id: String,
    view: View,
    rev: u64,
    title: String,
    text: String,
}

impl Base {
    fn of(object: &BoardObject, subject: Subject, view: View) -> Self {
        let text = match subject {
            Subject::Note => object.preview(),
            Subject::Group => None,
            Subject::Shape => object.full_text(),
        };
        Self {
            id: object.id.clone(),
            view,
            rev: object.rev,
            title: object.own_title().unwrap_or_default().to_owned(),
            text: text.unwrap_or_default().to_owned(),
        }
    }
}

/// What a key did in the editor. Every key is the editor's: none reaches the board.
#[derive(Debug, PartialEq, Eq)]
enum Typed {
    Changed,
    Input,
    Kept,
    Paste,
    /// Put this text, which Copy took, on the clipboard.
    Copy(String),
    /// Put this text, which Cut took, on the clipboard: it comes back where it was cut from, as
    /// what waits there by this ID, if the clipboard does not take it.
    Cut(String, u64),
    Save,
    Cancel,
}

/// What Save does.
#[derive(Debug, PartialEq)]
enum Save {
    Write(EditAction),
    /// An edit that changes nothing: it writes nothing.
    Unchanged,
    /// The note is not as the editor took it: nothing is sent, for this reason.
    Stale(&'static str),
}

struct Submitted {
    view: View,
    draft_version: u64,
    title: Option<String>,
    text: Option<String>,
    /// What the notice says once it lands.
    notice: &'static str,
}

/// What came to nothing since something began to wait for the clipboard, which the notice says
/// whatever order the answers came in ([`NoteEditor::settle`]): whether a Cut's text is back, the
/// size of the last paste that had no room, whether typing had none, whether a paste brought
/// nothing, and whether a Save waited when one of them, or an erase since it, took it back.
#[derive(Default)]
struct Said {
    back: bool,
    refused: Option<String>,
    full: bool,
    empty: bool,
    unsent: bool,
}

pub(super) struct NoteEditor {
    subject: Subject,
    /// None for a draft which has not been created on the host.
    base: Option<Base>,
    /// The title and text as the editor opened them: Save writes only what the user changed of
    /// them, so a host edit to the other one stays.
    opened: (String, String),
    /// Where a new note or text shape goes.
    frame: Frame,
    drawing_style: DrawingStyle,
    title: TextInput,
    text: TextInput,
    /// The pastes that wait for the clipboard to land in the title, and its Cuts that wait to hear
    /// whether it took their text.
    title_waiting: Waiting<TextInput>,
    /// The same, for the text.
    text_waiting: Waiting<TextInput>,
    draft_version: u64,
    /// What an input method composes in the field that has the keys, which it replaces only once
    /// it commits: until then the field, and what it selects, stay as they were.
    composition: Composition,
    field: Field,
    /// Why the last Save sent nothing or failed, and its color.
    notice: Option<(SharedString, u32)>,
    /// Only the verdict for this submitted draft may close the editor.
    sent: Option<Submitted>,
    /// This editor's stretch of typing: its pastes and its reads of the note are its own.
    session: u64,
    view: View,
    /// Whether the editor holds the note's whole title and text, which it reads first for a note
    /// that the host lists only the start of. Until it does, nothing is typed or saved.
    whole: bool,
    read: Read,
    /// A Save waits for the read: it goes on once the note is read, unless the note changed.
    resave: bool,
    pending_save: bool,
    said: Said,
}

impl NoteEditor {
    fn new(subject: Subject, base: Option<Base>, frame: Frame) -> Self {
        let (title, text) = base
            .as_ref()
            .map(|base| (base.title.clone(), base.text.clone()))
            .unwrap_or_default();
        Self {
            subject,
            view: base.as_ref().map_or((0, 0), |base| base.view),
            // A note's text, once it has one, and a group's title, or a shape's text.
            field: match (subject, &base) {
                (Subject::Note, None) | (Subject::Group, _) => Field::Title,
                _ => Field::Text,
            },
            opened: (title.clone(), text.clone()),
            title: TextInput::limited(title, LINE, NOTE_BYTES),
            text: TextInput::limited(text, LINES, NOTE_BYTES),
            title_waiting: Waiting::default(),
            text_waiting: Waiting::default(),
            base,
            frame,
            drawing_style: DrawingStyle::default(),
            draft_version: 0,
            composition: Composition::default(),
            notice: None,
            sent: None,
            session: 0,
            whole: true,
            read: Read::Idle,
            resave: false,
            pending_save: false,
            said: Said::default(),
        }
    }

    /// A new note centered on `[x, y]` on the board.
    fn create([x, y]: [f64; 2]) -> Self {
        let [w, h] = NEW_NOTE;
        let frame = Frame {
            x: (x - w / 2.).round(),
            y: (y - h / 2.).round(),
            w,
            h,
        };
        Self::new(Subject::Note, None, frame)
    }

    /// `object`'s editor, which is `subject`. A note that the host lists only the start of is read
    /// whole first.
    fn edit(object: &BoardObject, subject: Subject, view: View) -> Self {
        let mut base = Base::of(object, subject, view);
        let whole = !object.listed_start();
        if !whole {
            base.text.clear();
        }
        Self {
            whole,
            read: if whole { Read::Idle } else { Read::Wanted },
            ..Self::new(subject, Some(base), object.frame)
        }
    }

    /// Types `stroke`, unless a Save is on its way: Esc still leaves, which lets the Save go on.
    fn key(&mut self, stroke: &Keystroke, held: bool, saving: bool) -> Typed {
        let m = stroke.modifiers;
        let chord = m.control || m.platform;
        let key = stroke.key.as_str();
        match key {
            "escape" if !chord => return Typed::Cancel,
            "enter" if command(stroke, "enter") => return Typed::Save,
            _ if saving || !self.whole => return Typed::Kept,
            "tab" if !chord => {
                if held || self.subject != Subject::Note {
                    return Typed::Kept;
                }
                self.select(match self.field {
                    Field::Title => Field::Text,
                    Field::Text => Field::Title,
                });
                return Typed::Changed;
            }
            // Enter in a note's title goes on to its text, and saves a group's.
            "enter" if !chord && self.field == Field::Title => {
                if self.subject == Subject::Group {
                    return Typed::Save;
                }
                self.select(Field::Text);
                return Typed::Changed;
            }
            _ => {}
        }
        let composing = !self.composition.is_empty();
        let field = self.field;
        match self.active().key(stroke) {
            Some(Key::Edit(edit)) if composing => {
                // A key that moves ends what an input method composes, which stays out of the
                // field; one that erases ends it alone.
                if !matches!(edit, Edit::Erase(_)) {
                    self.apply(edit);
                }
                self.unmark();
                self.pending_save = false;
                self.resave = false;
            }
            Some(Key::Edit(edit)) => self.apply(edit),
            Some(Key::Kept) => {}
            Some(Key::Copy) => return Typed::Copy(self.active().selected().to_owned()),
            Some(Key::Cut) => {
                // What an input method composes goes first: its place would not follow the Cut.
                self.unmark();
                let text = self.active().selected().to_owned();
                let (input, waiting) = self.parts(field);
                let cut = waiting.cut(input);
                self.edited();
                return Typed::Cut(text, cut);
            }
            Some(Key::Paste) => return Typed::Paste,
            None if chord => return Typed::Kept,
            None if key == "enter" => {
                self.unmark();
                self.type_text(None, "\n");
            }
            // GPUI delivers both ordinary text and IME commits to the input handler.
            None => return Typed::Input,
        }
        Typed::Changed
    }

    fn select(&mut self, field: Field) {
        if self.field != field {
            self.unmark();
            self.field = field;
        }
    }

    fn input(&self, field: Field) -> &TextInput {
        match field {
            Field::Title => &self.title,
            Field::Text => &self.text,
        }
    }

    fn waiting(&self, field: Field) -> &Waiting<TextInput> {
        match field {
            Field::Title => &self.title_waiting,
            Field::Text => &self.text_waiting,
        }
    }

    /// `field`, and what waits to land in it.
    fn parts(&mut self, field: Field) -> (&mut TextInput, &mut Waiting<TextInput>) {
        match field {
            Field::Title => (&mut self.title, &mut self.title_waiting),
            Field::Text => (&mut self.text, &mut self.text_waiting),
        }
    }

    /// The field where `id` waits to land, if it still does.
    fn holder(&self, id: u64) -> Option<Field> {
        [Field::Title, Field::Text]
            .into_iter()
            .find(|&field| self.waiting(field).holds(id))
    }

    /// The field that has the keys.
    fn active(&self) -> &TextInput {
        self.input(self.field)
    }

    /// The draft changed: a Save that waited for the clipboard or a read is not sent, a verdict on
    /// an earlier one does not close the editor, and what an erase watched for that Save comes to
    /// erase is no matter ([`Waiting::unwatch`]).
    fn edited(&mut self) {
        self.pending_save = false;
        self.resave = false;
        self.draft_version += 1;
        self.title_waiting.unwatch();
        self.text_waiting.unwatch();
    }

    /// A key's `edit` of the field that has the keys. While a Save waits, an erase that may erase
    /// something once what waits comes out, whatever it shows erased, is for the answers to
    /// settle: the Save waits for them, and is for another draft only if it did erase something
    /// ([`Self::settle`]), so that one that turns out to erase nothing, as Backspace at the start
    /// of the text does, leaves it to go, and one that turns out to erase something takes it
    /// back, whatever it showed.
    fn apply(&mut self, edit: Edit) {
        let saving = self.pending_save || self.resave;
        let (input, waiting) = self.parts(self.field);
        let changed = if saving {
            waiting.edit_watched(input, edit)
        } else {
            Some(waiting.edit(input, edit))
        };
        if changed == Some(true) {
            self.edited();
        }
    }

    /// Types `text` over `at` of the field that has the keys, if the platform names it, or else
    /// over what it selects, unless the field has no room for it: then nothing changes, and the
    /// editor says so. While something waits, whether it had room is for the answers to settle.
    fn type_text(&mut self, at: Option<Kept>, text: &str) {
        let (input, waiting) = self.parts(self.field);
        if waiting.type_text(input, at, text).is_some() {
            self.edited();
        } else {
            self.notice = Some((self.full().into(), STALE));
        }
    }

    /// Why typing went nowhere: it would take the field past what it holds.
    fn full(&self) -> String {
        format!(
            "The {} is full: it holds at most {}.",
            self.subject.noun(),
            byte_size(NOTE_BYTES)
        )
    }

    /// The field that has the keys as the platform sees it, with what an input method composes in
    /// place of what it replaces once it commits.
    #[cfg(test)]
    fn visible_input(&self) -> Cow<'_, str> {
        self.composition.visible(self.active())
    }

    /// Where what an input method composes is in [`Self::visible_input`], in UTF-16 units: none
    /// while it composes nothing.
    #[cfg(test)]
    fn marked_range(&self) -> Option<Range<usize>> {
        self.composition.range(self.active())
    }

    /// What shows of what an input method composes in the field that has the keys, if anything.
    fn composing(&self) -> Option<Composing<'_>> {
        self.composition.composing()
    }

    /// What an input method composes now ([`Composition::mark`]), with a `range` named while
    /// something is composed counted from the start of what is composed on macOS, as AppKit counts
    /// it, else from the field's start. Returns whether what shows changed.
    fn mark(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) -> bool {
        self.mark_in(range, text, selected, cfg!(target_os = "macos"))
    }

    /// As [`Self::mark`], where a `range` named while something is composed counts from the start
    /// of what is composed if `relative`, as AppKit's does, else from the field's start.
    fn mark_in(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        relative: bool,
    ) -> bool {
        let input = match self.field {
            Field::Title => &self.title,
            Field::Text => &self.text,
        };
        if !self
            .composition
            .mark(input, range, text, selected, relative)
        {
            return false;
        }
        if !self.composition.is_empty() {
            // A Save that waits, for the clipboard or a read, is for the draft without it.
            self.pending_save = false;
            self.resave = false;
        }
        true
    }

    /// The input method stopped composing without committing what it composed, which goes: the
    /// field shows as it was. Returns whether what shows changed.
    fn unmark(&mut self) -> bool {
        self.composition.unmark()
    }

    /// The input method stopped composing, and what it composed stays, as AppKit's `unmarkText`
    /// has it: it goes into the field in place of what it replaces. Returns whether what shows
    /// changed.
    fn accept(&mut self) -> bool {
        let input = match self.field {
            Field::Title => &self.title,
            Field::Text => &self.text,
        };
        let commit = self.composition.accept(input);
        self.take(commit)
    }

    /// Text the platform commits while `modifiers` are down: as [`Self::commit_text`], unless a
    /// chord's key ended what a dead key composed ([`text_input::chorded`]): then the composition
    /// ends, committing nothing, and the field keeps what it selects for the chord.
    fn commit(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        modifiers: gpui::Modifiers,
    ) -> bool {
        if text_input::chorded(modifiers) {
            return self.unmark();
        }
        self.commit_text(range, text)
    }

    /// Text the platform commits over `range` of [`Self::visible_input`], in UTF-16 units, or else
    /// over what an input method composed, or over what is selected ([`Composition::commit`]).
    /// Returns whether what shows changed.
    fn commit_text(&mut self, range: Option<Range<usize>>, text: &str) -> bool {
        let input = match self.field {
            Field::Title => &self.title,
            Field::Text => &self.text,
        };
        let commit = self.composition.commit(input, range, text);
        self.take(commit)
    }

    /// Types what the platform committed, if anything: whether what shows changed.
    fn take(&mut self, commit: Commit) -> bool {
        match commit {
            Commit::Kept(changed) => changed,
            Commit::Type(at, text) => {
                self.type_text(at, &text);
                true
            }
        }
    }

    /// Why the draft cannot go over its object as `scene` shows it, if it cannot: the object left,
    /// or it changed since the editor took it, which the editor takes up now, so that the next
    /// Save replaces it, or reads a note again first if the host lists only its start, or if the
    /// board was read anew since.
    fn stale(&mut self, scene: &Scene) -> Option<&'static str> {
        let base = self.base.as_ref()?;
        let Some(object) = scene
            .object(&base.id)
            .filter(|object| Subject::of(object) == Some(self.subject))
        else {
            return Some(GONE);
        };
        if base.view != self.view && self.subject == Subject::Note {
            return Some(REREAD);
        }
        // Its revision alone says whether it changed since the editor read it whole. A snapshot
        // older than that read shows an older one.
        if object.listed_start() {
            return (object.rev > base.rev).then_some(REREAD);
        }
        self.adopt(Base::of(object, self.subject, self.view))
    }

    /// Takes up `now`, the note as the host holds it, as what Save writes over. Why the draft cannot
    /// go over it unchanged, if it changed since the editor took it.
    fn adopt(&mut self, now: Base) -> Option<&'static str> {
        let base = self.base.as_mut()?;
        if now == *base {
            return None;
        }
        // A late verdict has content but no current snapshot revision. Adopt the revision if
        // those fields still match; otherwise the next save needs the usual conflict check.
        let saved = (base.rev == 0 || base.view != now.view)
            && now.title == base.title
            && now.text == base.text;
        *base = now;
        (!saved).then_some(CHANGED)
    }

    fn observe_opening(&mut self, view: View) {
        if self.view == view {
            return;
        }
        self.view = view;
        self.resave = false;
        self.pending_save = false;
        if self.base.is_some() {
            // A snapshot shows a group's title and a shape's text whole.
            if self.subject == Subject::Note {
                self.read = Read::Wanted;
            }
            self.notice = None;
        }
    }

    /// Has the note read whole again, before Save goes over it. With `resave`, Save goes on once
    /// it is, unless the note changed.
    fn reread(&mut self, resave: bool) {
        if self.read == Read::Idle {
            self.read = Read::Wanted;
        }
        self.resave |= resave;
        self.notice = None;
    }

    /// The read to start, with the editor session and board opening it belongs to.
    fn start_read(&mut self) -> Option<(u64, View, String)> {
        if self.read != Read::Wanted {
            return None;
        }
        let id = self.base.as_ref()?.id.clone();
        self.read = Read::Reading(self.view);
        Some((self.session, self.view, id))
    }

    /// The note as `object.get` read it, or why it could not be read. The first read opens the
    /// note whole; a later one is what Save writes over from now on. Returns whether a Save waits
    /// on the read and can go on now.
    fn finish_read(&mut self, view: View, read: Result<NoteText, TransportError>) -> bool {
        if self.read != Read::Reading(view) {
            return false;
        }
        self.read = Read::Idle;
        let resave = std::mem::take(&mut self.resave);
        let note = match read {
            Ok(note) => note,
            Err(TransportError::Server { code, .. }) if code == "not_found" => {
                self.pending_save = false;
                self.notice = Some((GONE.into(), STALE));
                return false;
            }
            Err(TransportError::AmbiguousNote) => {
                self.pending_save = false;
                self.notice = Some((
                    "Close other boards on this host, then Save to read this note.".into(),
                    STALE,
                ));
                return false;
            }
            Err(error) => {
                self.pending_save = false;
                self.notice = Some((
                    format!("Could not read the whole note ({error}). Save tries again.").into(),
                    ERROR,
                ));
                return false;
            }
        };
        let now = Base {
            id: note.id,
            view,
            rev: note.rev,
            title: note.title,
            text: note.markdown,
        };
        self.notice = None;
        if !self.whole {
            self.whole = true;
            self.opened = (now.title.clone(), now.text.clone());
            self.title.set(now.title.clone());
            self.text.set(now.text.clone());
            self.base = Some(now);
            return false;
        }
        if self.base.as_ref().is_some_and(|base| base.view != view) {
            // Untouched fields follow the restored note; fields with user work stay in the draft.
            // One the host holds as it was stays as it is, caret and selection too.
            let untouched = |field| {
                (self.composition.is_empty() || self.field != field)
                    && self.waiting(field).is_empty()
            };
            let title = self.title.text() == self.opened.0 && untouched(Field::Title);
            let text = self.text.text() == self.opened.1 && untouched(Field::Text);
            if title && self.title.text() != now.title {
                self.opened.0.clone_from(&now.title);
                self.title.set(now.title.clone());
            }
            if text && self.text.text() != now.text {
                self.opened.1.clone_from(&now.text);
                self.text.set(now.text.clone());
            }
            if title && text {
                // Nothing to write: a Save that waited for the read goes on, and finds so.
                self.base = Some(now);
                return resave;
            }
        }
        match self.adopt(now) {
            Some(problem) => {
                self.pending_save = false;
                self.notice = Some((problem.into(), STALE));
                false
            }
            None => resave,
        }
    }

    /// The reply to the read started for `view`, with `now` the opening an edit goes to now: none
    /// while the board cannot take one. A reply that comes while the board cannot take an edit, or
    /// for another opening, is let go, and the read it answers is wanted again, so that it starts
    /// anew once the board is back as it was. Returns whether a Save waits on the read and can go
    /// on now.
    fn read_reply(
        &mut self,
        now: Option<View>,
        view: View,
        read: Result<NoteText, TransportError>,
    ) -> bool {
        if now == Some(view) {
            return self.finish_read(view, read);
        }
        // A later read, for the opening the board has now, is not this one's to stop.
        if self.read == Read::Reading(view) {
            self.read = Read::Wanted;
        }
        false
    }

    /// Ctrl+V: a paste over what is selected where the keys type now, which waits for the
    /// clipboard: what it replaces goes at once. A Save that waited, or the verdict on one, is for
    /// the draft without it. Returns its ID.
    fn paste(&mut self) -> u64 {
        // What an input method composes goes first: its place would not follow the paste.
        self.unmark();
        self.edited();
        let (input, waiting) = self.parts(self.field);
        waiting.paste(input)
    }

    /// The clipboard answered paste `id` with `pasted`, or with nothing. A title takes the first
    /// line even if the paste is too long to read whole; the text takes none of a paste too long
    /// to read whole, which has no room. One that can no longer change the field went already,
    /// and its answer says nothing, nor stops a Save that waits for another. Returns whether it
    /// waited.
    fn pasted(&mut self, id: u64, pasted: Option<Pasted>) -> bool {
        let Some(field) = self.holder(id) else {
            return false;
        };
        if !self.waiting(field).awaits(id) {
            return true;
        }
        let text = match pasted {
            Some(pasted) if pasted.len() > NOTE_BYTES && field == Field::Text => {
                let size = pasted.size();
                self.settle(field, |input, waiting, keep| {
                    waiting.too_long(input, id, size, keep)
                });
                return true;
            }
            Some(pasted) if field == Field::Title => pasted.into_line(),
            Some(pasted) => pasted.into_text(),
            None => String::new(),
        };
        let text = (!text.is_empty()).then_some(text);
        self.settle(field, |input, waiting, keep| {
            waiting.came(input, id, text, keep)
        });
        true
    }

    /// The clipboard took the text of Cut `id`, or did not and hands `text` back: then it is back
    /// as though it had never gone ([`Self::settle`]). Returns whether the Cut still waited.
    fn cut_back(&mut self, id: u64, text: Option<String>) -> bool {
        let Some(field) = self.holder(id) else {
            return false;
        };
        self.settle(field, |input, waiting, keep| {
            waiting.came(input, id, text, keep)
        });
        true
    }

    /// The clipboard answered what waits in `field`, which `came` hands to it: the field takes
    /// it, as one change of the draft. What came to nothing once nothing before it waited, and
    /// that no later step made no matter, says so ([`Heard`]): a paste, or typing, that had no
    /// room lands nowhere, the field, and what it selects, stay as they were, a Save that waited
    /// is not sent, and the editor says why; a paste that brought nothing does not send a Save
    /// that waited for it, and the editor says so; a Cut's text comes back, and a Save that waited
    /// for the clipboard is not sent, so that the user sees the text first. The editor says what
    /// came back and, after it, why something did not land: neither hides the other. An erase
    /// since the last Save that it turns out erased something sends it not either; one before it
    /// is part of the draft that that Save is for ([`Self::defer_save`]). What an input method
    /// composes stays in place of what it replaces: what is selected, if it went over that, or
    /// else the text that it replaces.
    fn settle(
        &mut self,
        field: Field,
        came: impl FnOnce(&mut TextInput, &mut Waiting<TextInput>, &mut [Kept]) -> Option<Heard>,
    ) {
        let composing = field == self.field;
        let mut keep = if composing {
            self.composition.held()
        } else {
            None
        };
        let (input, waiting) = self.parts(field);
        let Some(heard) = came(input, waiting, keep.as_mut_slice()) else {
            return;
        };
        if composing {
            let input = match field {
                Field::Title => &self.title,
                Field::Text => &self.text,
            };
            self.composition.moved(input, keep);
        }
        if heard.changed {
            self.draft_version += 1;
        }
        let failed = heard.refused.is_some() || heard.full || heard.empty || heard.back;
        if failed || heard.erased {
            let said = &mut self.said;
            said.unsent |= self.pending_save;
            said.back |= heard.back;
            said.full |= heard.full;
            said.empty |= heard.empty;
            if heard.refused.is_some() {
                said.refused = heard.refused;
            }
            self.pending_save = false;
        }
        if failed && let Some(notice) = self.said() {
            self.notice = Some((notice.into(), STALE));
        }
        if !self.waiting_any() {
            self.said = Said::default();
        }
    }

    /// What the notice says of what came to nothing since something began to wait for the
    /// clipboard: that a Cut's text is back, and after it why something did not land, if
    /// anything did not.
    fn said(&self) -> Option<String> {
        let said = &self.said;
        let why = if let Some(size) = &said.refused {
            Some(self.too_long(size))
        } else if said.full {
            Some(self.full())
        } else if said.empty && said.unsent {
            Some("No clipboard text. Save was not sent.".to_owned())
        } else {
            None
        };
        if !said.back {
            return why;
        }
        let back = "The clipboard did not take the cut text: it is back.";
        Some(why.map_or_else(|| back.to_owned(), |why| format!("{back} {why}")))
    }

    /// Why a paste `size` long lands nowhere: it would take its field past what it holds.
    fn too_long(&self, size: &str) -> String {
        format!(
            "Too long to paste: {size}. A {} holds at most {}.",
            self.subject.noun(),
            byte_size(NOTE_BYTES)
        )
    }

    /// Whether what waits for the clipboard may still change either field: a paste that no edit
    /// replaced since it was asked for, or the text of a Cut, to hear whether the clipboard took
    /// it.
    fn waiting_any(&self) -> bool {
        !self.title_waiting.is_empty() || !self.text_waiting.is_empty()
    }

    /// Save waits: for the note's read, or for the clipboard.
    fn waits(&self) -> bool {
        self.read != Read::Idle || self.waiting_any()
    }

    /// Save while something waits for the clipboard: it goes once nothing does, for the draft as
    /// it is now, with each erase before it, whatever that comes to erase
    /// ([`Waiting::unwatch`]), which may leave nothing to wait for. Returns whether something
    /// waits.
    fn defer_save(&mut self) -> bool {
        self.title_waiting.unwatch();
        self.text_waiting.unwatch();
        if !self.waiting_any() {
            return false;
        }
        self.pending_save = true;
        true
    }

    /// Save while the note's read is under way: once that read ends, Save goes on, unless the
    /// read finds the note changed on the host or cannot read it ([`Self::finish_read`]), as a
    /// reconnect's read of a note open whole does; the first read of a long note gives Save
    /// nothing to go on with. Returns whether a read is under way, which Save then waits for.
    fn save_after_read(&mut self) -> bool {
        if self.read == Read::Idle {
            return false;
        }
        self.resave |= self.whole;
        true
    }

    fn paste_save_ready(&self) -> bool {
        self.pending_save && self.sent.is_none() && !self.waits()
    }

    /// Save found no board that can take an edit, which the editor says: it sends nothing, and a
    /// Save that waited for a paste or a read is over, so that once the board is back the editor
    /// neither says that it saves nor saves unasked.
    fn unsent(&mut self) {
        self.pending_save = false;
        self.resave = false;
    }

    pub(super) fn drawing_draft(&self) -> bool {
        self.subject == Subject::Shape && self.base.is_none()
    }

    fn save(&mut self, scene: &Scene) -> Save {
        let title = self.title.text() != self.opened.0;
        let text = self.text.text() != self.opened.1;
        if self.base.is_some() && !title && !text {
            return Save::Unchanged;
        }
        let stale = self.stale(scene);
        if let Some(problem @ (GONE | REREAD)) = stale {
            return Save::Stale(problem);
        }
        let Some(base) = &self.base else {
            if self.drawing_draft() {
                let text = self.text.text();
                return if text.trim().is_empty() {
                    Save::Unchanged
                } else {
                    Save::Write(EditAction::CreateDrawing {
                        frame: self.frame,
                        drawing: Drawing::Text(text.to_owned()),
                        style: self.drawing_style,
                    })
                };
            }
            return Save::Write(EditAction::CreateNote {
                frame: self.frame,
                title: self.title.text().to_owned(),
                markdown: self.text.text().to_owned(),
            });
        };
        let title = title && self.title.text() != base.title;
        let text = text && self.text.text() != base.text;
        if !title && !text {
            return Save::Unchanged;
        }
        if let Some(problem) = stale {
            return Save::Stale(problem);
        }
        let (id, rev) = (base.id.clone(), base.rev);
        Save::Write(match self.subject {
            Subject::Note => EditAction::Note {
                id,
                rev,
                title: title.then(|| self.title.text().to_owned()),
                markdown: text.then(|| self.text.text().to_owned()),
            },
            Subject::Group => EditAction::Label {
                id,
                rev,
                prop: "title",
                text: self.title.text().to_owned(),
            },
            Subject::Shape => EditAction::Label {
                id,
                rev,
                prop: "text",
                text: self.text.text().to_owned(),
            },
        })
    }

    fn submit(&mut self, action: &EditAction) {
        let (title, text) = match action {
            EditAction::CreateNote {
                title, markdown, ..
            } => (Some(title.clone()), Some(markdown.clone())),
            EditAction::CreateDrawing {
                drawing: Drawing::Text(text),
                ..
            } => (None, Some(text.clone())),
            EditAction::Note {
                title, markdown, ..
            } => (title.clone(), markdown.clone()),
            EditAction::Label {
                prop: "title",
                text,
                ..
            } => (Some(text.clone()), None),
            EditAction::Label { text, .. } => (None, Some(text.clone())),
            _ => unreachable!("only the editor's writes are submitted here"),
        };
        self.sent = Some(Submitted {
            view: self.view,
            draft_version: self.draft_version,
            title,
            text,
            notice: saved(action),
        });
    }

    pub(super) fn forget_save(&mut self) {
        self.sent = None;
    }

    pub(super) fn park(&mut self) {
        clipboard::abandon(self.session);
        self.composition.unmark();
        self.title_waiting.cancel(&mut self.title);
        self.text_waiting.cancel(&mut self.text);
        self.sent = None;
        self.resave = false;
        self.pending_save = false;
        if matches!(self.read, Read::Reading(_)) {
            self.read = Read::Wanted;
        }
    }

    pub(super) fn resume(&mut self, session: u64) {
        self.session = session;
    }

    fn late_verdict(
        &self,
        epoch: u64,
        result: &Result<EditOutcome, TransportError>,
    ) -> Option<Finished> {
        self.sent.as_ref().filter(|sent| sent.view.1 == epoch)?;
        Some(match result {
            Ok(EditOutcome::Created(id)) => Finished::Saved(Some(id.clone())),
            Ok(EditOutcome::Updated) => Finished::Saved(None),
            _ => Finished::Unsaved,
        })
    }

    /// Returns whether the accepted save is still the current draft.
    fn saved(&mut self, created: Option<&str>) -> bool {
        let Some(sent) = self.sent.take() else {
            return false;
        };
        if sent.draft_version == self.draft_version
            && self.composition.is_empty()
            && !self.waiting_any()
        {
            return true;
        }
        if let Some(id) = created {
            self.base = Some(Base {
                id: id.into(),
                view: sent.view,
                rev: 0,
                title: String::new(),
                text: String::new(),
            });
        }
        if let Some(base) = &mut self.base
            && base.view == sent.view
        {
            base.rev = 0;
            if let Some(title) = sent.title {
                base.title.clone_from(&title);
                self.opened.0 = title;
            }
            if let Some(text) = sent.text {
                base.text.clone_from(&text);
                self.opened.1 = text;
            }
        }
        if created.is_some() && sent.view != self.view {
            self.reread(false);
        }
        self.notice = Some((
            "Earlier draft saved. Your newer changes are still here.".into(),
            MUTED,
        ));
        false
    }

    fn status(
        &self,
        saving: bool,
        availability: &Availability,
        scene: &Option<Scene>,
    ) -> (SharedString, u32) {
        if saving {
            ("Saving…".into(), MUTED)
        } else if editable(availability, scene).is_none() {
            (offline(availability).into(), STALE)
        } else if self.read != Read::Idle {
            ("Reading the whole note from the host…".into(), MUTED)
        } else if self.pending_save {
            ("Saving after paste…".into(), MUTED)
        } else if self.title_waiting.pasting() || self.text_waiting.pasting() {
            ("Pasting…".into(), MUTED)
        } else if let Some(notice) = &self.notice {
            notice.clone()
        } else {
            let save = match (self.subject, cfg!(target_os = "macos")) {
                (Subject::Note, true) => "Tab: Title or text   ·   ⌘↩: Save",
                (Subject::Note, false) => "Tab: Title or text   ·   Ctrl+Enter: Save",
                (Subject::Group, true) => "↩: Save",
                (Subject::Group, false) => "Enter: Save",
                (Subject::Shape, true) => "⌘↩: Save",
                (Subject::Shape, false) => "Ctrl+Enter: Save",
            };
            (save.into(), MUTED)
        }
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
        } else if let Some(editor) = &self.editor {
            Some((editor.active(), &editor.composition))
        } else if let Some(switcher) = &self.switcher {
            Some((switcher.filter(), switcher.composition()))
        } else if self.composer_owns_input() {
            Some((self.composer.input(), self.composer.composition()))
        } else if let Some(find) = &self.find {
            Some((find.query(), find.composition()))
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
        } else if let Some(editor) = &self.editor {
            editor.whole && !self.edits.saving()
        } else {
            self.switcher.is_some()
                || self.find.is_some()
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
        let saving = self.edits.saving();
        let accept = cfg!(target_os = "macos");
        let changed = if self.browsers.dialog().is_some() {
            // X11 can unmark before dispatching the OK click.
            self.uncompose(true)
        } else if let Some(editor) = self.editor.as_mut() {
            if accept && !saving && editor.whole { editor.accept() } else { editor.unmark() }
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
        } else if let Some(editor) = &mut self.editor {
            !self.edits.saving() && editor.whole && editor.commit(range, text, modifiers)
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
        } else if let Some(editor) = self.editor.as_mut() {
            !self.edits.saving() && editor.whole && editor.mark(range, text, selected)
        } else if let Some(sheet) = &mut self.connection.sheet {
            sheet.compose(range, text, selected)
        } else if self.switcher.is_some() {
            self.switcher_compose(range, text, selected)
        } else if self.find.is_some() {
            self.find_compose(range, text, selected)
        } else {
            self.inspector.is_none() && self.answering.mark_text(range, text, selected)
        };
        if changed {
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

/// A field: what shows of its text around its caret, which shows while it has the keys.
fn text_box(editor: &NoteEditor, field: Field, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
    let placeholder = match (field, editor.subject) {
        (Field::Title, Subject::Group) => "Group title",
        (Field::Title, _) => "Title",
        (Field::Text, _) => "Text",
    };
    let focused = editor.field == field;
    let composing = focused.then(|| editor.composing()).flatten();
    let color = if editor.drawing_style.color == DrawingColor::Default {
        INK
    } else {
        drawing_color(editor.drawing_style.color)
    };
    div()
        .px_2()
        .py_1()
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(if focused { FOCUS_RING } else { HAIRLINE }))
        .bg(rgb(TILE))
        .text_size(chrome.px(13.))
        .cursor(CursorStyle::IBeam)
        .child(text_input::render_colored(
            editor.input(field),
            composing,
            focused,
            placeholder,
            color,
        ))
        .when(focused, |field| field.relative().child(input_handler(cx)))
}

/// Why Save sends nothing while the board is not live and named.
fn offline(availability: &Availability) -> &'static str {
    match availability {
        Availability::Closed => "The host closed this board: Save sends nothing until it reopens.",
        Availability::Live => "This host does not name its board's opening: Save sends nothing.",
        _ if availability.retries() && cfg!(target_os = "macos") => {
            "Not connected: ⌘R reconnects. Your text stays here."
        }
        _ if availability.retries() => "Not connected: Ctrl+R reconnects. Your text stays here.",
        _ => "Not connected: Save sends nothing. Your text stays here.",
    }
}

impl Viewer {
    pub(super) fn new_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_scene().is_none() {
            self.edits.notice = Some("Board editing is unavailable.".into());
        } else if !self.edits.busy() {
            let frame = self.new_tile_frame(NEW_NOTE, window);
            self.camera = pan_to(self.camera, frame, self.clear_of_chrome(self.viewport(window)));
            self.open_editor(NoteEditor::create([frame.x + frame.w / 2., frame.y + frame.h / 2.]), window, cx);
        }
    }

    pub(super) fn new_shape_text(
        &mut self,
        frame: Frame,
        view: View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut editor = NoteEditor::new(Subject::Shape, None, frame);
        editor.view = view;
        editor.drawing_style = self.drawing_style;
        self.open_editor(editor, window, cx);
        self.latch_key();
        window.notify_text_input_changed(&self.keyboard);
    }

    /// `e`: the editor for the selected note, group, or rectangle, ellipse or text shape. The host
    /// lists only the start of a long note, which the editor reads whole before anything is typed
    /// into it.
    pub(super) fn edit_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.edit_scene() else {
            self.edits.notice = Some("Board editing is unavailable.".into());
            return;
        };
        let Some(object) = self.selection.single().and_then(|id| scene.object(id)) else {
            return;
        };
        let view = (self.link, scene.epoch);
        match Subject::of(object) {
            // Taking up its text costs a copy per field, which a busy viewer would only drop.
            Some(_) if self.edits.busy() => {}
            Some(subject) => {
                let editor = NoteEditor::edit(object, subject, view);
                self.open_editor(editor, window, cx);
            }
            None => {
                self.edits.notice = Some(
                    "Only notes, groups, and rectangles, ellipses or text can be edited.".into(),
                )
            }
        }
    }

    fn open_editor(&mut self, mut editor: NoteEditor, window: &mut Window, cx: &mut Context<Self>) {
        editor.session = self.answering.stretch();
        self.editor = Some(editor);
        self.leave_tile(window, cx);
        self.space_down = false;
        self.drag = None;
        self.zoom_scroll = 0.;
        self.overlay_click = false;
    }

    pub(super) fn read_editor(&mut self, cx: &mut Context<Self>) {
        let Some(scene) = editable(&self.availability, &self.scene) else {
            return;
        };
        let Some(editor) = &mut self.editor else {
            return;
        };
        editor.observe_opening((self.link, scene.epoch));
        let Some((session, view, id)) = editor.start_read() else {
            return;
        };
        let host = self.host.clone();
        cx.spawn(async move |this, cx| {
            let read = match host {
                Some(host) => host.note(view.1, id).await,
                None => Err(TransportError::Unsent),
            };
            let _ = this.update(cx, |viewer, cx| {
                let now = editable(&viewer.availability, &viewer.scene)
                    .map(|scene| (viewer.link, scene.epoch));
                let Some(editor) = viewer
                    .editor
                    .as_mut()
                    .filter(|editor| editor.session == session)
                else {
                    return;
                };
                if editor.read_reply(now, view, read) {
                    viewer.save_note();
                }
                viewer.resume_paste_save();
                cx.notify();
            });
        })
        .detach();
    }

    /// Ctrl+V: the clipboard's text where the editor's keys type, read off the UI thread as an
    /// answer's paste is. Pastes do not wait for each other: each lands where it was asked for.
    fn paste_note(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        let (session, id) = (editor.session, editor.paste());
        let pasted = clipboard::text(cx, session, id);
        cx.spawn(async move |this, cx| {
            let pasted = pasted.await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer
                    .editor
                    .as_mut()
                    .filter(|editor| editor.session == session)
                    .is_some_and(|editor| editor.pasted(id, pasted))
                {
                    viewer.resume_paste_save();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn editor_key(
        &mut self,
        stroke: &Keystroke,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Only printable input propagates to the platform. Shortcuts stay on key-down.
        // Ctrl+R reconnects a lost link, as `r` does on the board, and the draft stays.
        if command(stroke, "r") {
            cx.stop_propagation();
            if !held && self.availability.retries() {
                self.connect(window, cx);
                cx.notify();
            }
            return;
        }
        let saving = self.edits.saving();
        let Some(editor) = &mut self.editor else {
            return;
        };
        let (typed, session) = (editor.key(stroke, held, saving), editor.session);
        if typed == Typed::Input {
            return;
        }
        cx.stop_propagation();
        match typed {
            Typed::Input => unreachable!(),
            Typed::Changed => window.notify_text_input_changed(&self.keyboard),
            Typed::Kept => return,
            Typed::Paste => self.paste_note(cx),
            Typed::Copy(text) => {
                clipboard::write(cx, text).detach();
                window.notify_text_input_changed(&self.keyboard);
            }
            Typed::Cut(text, id) => {
                Self::cut(window, cx, text, move |viewer, back, _, _| {
                    let heard = viewer
                        .editor
                        .as_mut()
                        .filter(|editor| editor.session == session)
                        .is_some_and(|editor| editor.cut_back(id, back));
                    viewer.resume_paste_save();
                    heard
                });
                window.notify_text_input_changed(&self.keyboard);
            }
            Typed::Save if held => return,
            Typed::Save => self.save_note(),
            Typed::Cancel if held => return,
            Typed::Cancel => self.close_editor(),
        }
        cx.notify();
    }

    /// Closes the editor, and stops a read of the clipboard for its pastes, even one that an edit
    /// replaced, which no longer counts as pasting. A key still held down from typing into it does
    /// nothing more until it comes up, though the editor closed without a key, so that it never
    /// acts on the board.
    pub(super) fn close_editor(&mut self) {
        if let Some(editor) = self.editor.take() {
            clipboard::abandon(editor.session);
        }
        self.latch_key();
    }

    fn resume_paste_save(&mut self) {
        if self
            .editor
            .as_ref()
            .is_some_and(NoteEditor::paste_save_ready)
        {
            self.save_note();
        }
    }

    /// Save: one write, which the editor waits for, if the board is live and the note as the
    /// editor took it. An edit that changes nothing writes nothing and closes the editor. Save
    /// waits for a paste or a read of the note, and reads a long note again that changed on the
    /// host, or that could not be read, before it writes.
    fn save_note(&mut self) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some(scene) = editable(&self.availability, &self.scene) else {
            editor.unsent();
            return;
        };
        editor.observe_opening((self.link, scene.epoch));
        if editor.defer_save() {
            return;
        }
        if self.edits.busy() || editor.sent.is_some() || editor.save_after_read() {
            return;
        }
        editor.pending_save = false;
        if !editor.whole {
            editor.reread(false);
            return;
        }
        match editor.save(scene) {
            Save::Write(action) => {
                editor.notice = None;
                editor.unmark();
                editor.submit(&action);
                let edit = self.edits.author(scene.epoch, action);
                self.send_edit(edit);
            }
            Save::Unchanged => {
                self.close_editor();
                self.edits.notice = Some("No changes to save.".into());
            }
            Save::Stale(REREAD) => editor.reread(true),
            Save::Stale(problem) => editor.notice = Some((problem.into(), STALE)),
        }
    }

    /// The host's verdict on an edit: the editor closes once its write lands, selecting the note it
    /// created, and keeps its text, saying why, if the write did not land.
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
            Finished::Edit | Finished::Closed(_) => {}
            Finished::Saved(created) => {
                if self
                    .editor
                    .as_mut()
                    .is_some_and(|editor| editor.saved(created.as_deref()))
                {
                    self.close_editor();
                }
                if let Some(id) = created {
                    self.selection.select(&id);
                }
                self.resume_paste_save();
            }
            Finished::Unsaved => {
                if let Some(editor) = &mut self.editor {
                    editor.sent = None;
                    editor.pending_save = false;
                }
                self.keep_draft();
            }
        }
        self.reconcile_group_selection();
    }

    /// The editor's Save did not land, or the viewer stopped waiting for it: the text stays, and
    /// the editor says why.
    pub(super) fn keep_draft(&mut self) {
        if let (Some(editor), Some(scene)) = (&mut self.editor, &self.scene) {
            editor.notice = match editor.stale(scene) {
                Some(REREAD) => return editor.reread(false),
                Some(problem) => Some((problem.into(), STALE)),
                None => self.edits.notice.clone().map(|notice| (notice, ERROR)),
            };
        }
    }

    /// A verdict that came after the viewer stopped waiting. Only the submitted draft can close.
    pub(super) fn late_save(
        &mut self,
        epoch: u64,
        result: &Result<EditOutcome, TransportError>,
    ) -> bool {
        let Some((finished, notice)) = self.editor.as_ref().and_then(|editor| {
            let finished = editor.late_verdict(epoch, result)?;
            Some((finished, editor.sent.as_ref()?.notice))
        }) else {
            return false;
        };
        if let Finished::Saved(_) = &finished {
            self.edits.notice = Some(notice.into());
        }
        self.finish_edit(finished);
        true
    }

    pub(super) fn note_editor(&self, cx: &Context<Self>) -> Option<Div> {
        let editor = self.editor.as_ref()?;
        let chrome = self.chrome_text();
        let saving = self.edits.saving();
        let (status, color) = editor.status(saving, &self.availability, &self.scene);
        let field = |field: Field| {
            cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                if let Some(editor) = viewer.editor.as_mut().filter(|_| event.click_count == 1) {
                    editor.select(field);
                    window.notify_text_input_changed(&viewer.keyboard);
                    cx.notify();
                }
            })
        };
        let button = |label: &'static str, key: &'static str, enabled: bool| {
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
                .text_color(rgb(if enabled { INK } else { MUTED }))
                .when(enabled, |button| button.cursor_pointer())
                .child(label)
                .child(div().text_color(rgb(MUTED)).child(key))
        };
        let (title, save) = match (editor.subject, &editor.base) {
            (Subject::Note, None) => ("New note", "Ctrl+Enter"),
            (Subject::Note, Some(_)) => ("Edit note", "Ctrl+Enter"),
            (Subject::Group, _) => ("Rename group", "Enter"),
            (Subject::Shape, None) => ("New text", "Ctrl+Enter"),
            (Subject::Shape, Some(_)) => ("Edit text", "Ctrl+Enter"),
        };
        let save = match save {
            _ if !cfg!(target_os = "macos") => save,
            "Enter" => "↩",
            _ => "⌘↩",
        };
        let panel = div()
            .max_w(chrome.px(560.))
            .child(chrome_heading(
                div().text_size(chrome.px(15.)).font_weight(gpui::FontWeight::SEMIBOLD).child(title),
                "Esc to cancel",
                chrome,
            ))
            .children(editor.subject.fields().iter().map(|&input| {
                text_box(editor, input, chrome, cx)
                    .when(input == Field::Text, |text| text.min_h(chrome.px(128.)))
                    .on_mouse_down(MouseButton::Left, field(input))
            }))
            .child(
                div()
                    .flex_none()
                    .truncate()
                    .text_size(chrome.px(12.))
                    .text_color(rgb(color))
                    .child(status),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .text_size(chrome.px(12.))
                    .child(
                        button(
                            "Save",
                            save,
                            !saving && editor.sent.is_none() && !editor.waits(),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|viewer, event: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if event.click_count == 1 {
                                    viewer.save_note();
                                    viewer.overlay_click = viewer.editor.is_none();
                                    cx.notify();
                                }
                            }),
                        ),
                    )
                    .child(button("Cancel", "Esc", true).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|viewer, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if event.click_count == 1 {
                                viewer.close_editor();
                                viewer.overlay_click = true;
                                cx.notify();
                            }
                        }),
                    )),
            );
        // A click outside the dialog keeps the text: only Esc or Cancel discards it.
        Some(modal(panel, 56., cx, |_| {}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_input::test_chords::{SELECT_TO_END, SELECT_TO_START, TEXT_START};
    use serde_json::{Value, json};

    const FIRST: View = (1, 7);

    fn edit(board: &Scene) -> NoteEditor {
        NoteEditor::edit(board.object("obj_note").unwrap(), Subject::Note, FIRST)
    }

    fn scene(objects: Vec<Value>) -> Scene {
        let snapshot = json!({
            "board": "brd_notes", "root": "/notes", "revision": 1, "opening": "o1",
            "objects": objects,
        });
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    fn note(rev: u64, title: Option<&str>, markdown: &str) -> Value {
        let mut props = json!({"markdown": markdown});
        if let Some(title) = title {
            props["title"] = json!(title);
        }
        json!({
            "id": "obj_note", "type": "note", "z": 1, "rev": rev,
            "frame": {"x": 10, "y": 20, "w": 280, "h": 160}, "props": props
        })
    }

    /// A key as the platform reports it: a character or Space types itself unless Ctrl or Cmd is
    /// down.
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

    fn press(editor: &mut NoteEditor, chords: &[&'static str]) -> Vec<Typed> {
        chords
            .iter()
            .map(|chord| {
                let stroke = stroke(chord);
                match editor.key(&stroke, false, false) {
                    Typed::Input => match stroke.key_char.as_deref() {
                        Some(text) if editor.commit_text(None, text) => Typed::Changed,
                        _ => Typed::Kept,
                    },
                    typed => typed,
                }
            })
            .collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn clicking_back_into_the_browser_after_saving_a_new_note_restores_typing() {
        use super::super::{
            app_menu::Invoke,
            browser_tiles::tests::{next_event, with_page},
            shortcuts_config::Action,
            xy,
        };

        with_page(|cx, handle, events| {
            handle.update(cx, |viewer, window, cx| {
                let scene = viewer.scene.as_mut().unwrap();
                scene.opening = Some("o1".into());
                let view = (viewer.link, scene.epoch);
                assert!(viewer.browsers.typing(viewer.selection.single()));
                let previous_focus = cx.focus_handle();
                previous_focus.focus(window, cx);
                assert!(!viewer.keyboard.is_focused(window));

                viewer.menu_invoke(&Invoke(Action::NewNote), window, cx);
                assert!(viewer.keyboard.is_focused(window));
                assert_eq!(next_event(&events), json!({"kind":"focus", "on":false}));

                let editor = viewer.editor.as_mut().unwrap();
                editor.observe_opening(view);
                assert!(editor.commit_text(None, "New note"));
                let Save::Write(action) = editor.save(viewer.scene.as_ref().unwrap()) else {
                    panic!("expected a note create");
                };
                editor.submit(&action);
                viewer.edits.author(view.1, action);
                let saved = viewer.edits.finish(Ok(EditOutcome::Created("obj_new".into())));
                viewer.finish_edit(saved);
                assert!(viewer.editor.is_none());
                assert_eq!(viewer.selection.single(), Some("obj_new"));

                let click = MouseDownEvent {
                    button: MouseButton::Left,
                    position: gpui::point(px(150.), px(100.)),
                    modifiers: gpui::Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                };
                viewer.press_board(&click, xy(click.position), window, cx);
                assert_eq!(next_event(&events)["action"], "down");
                assert_eq!(viewer.selection.single(), Some("obj_page"));
                assert!(viewer.browsers.typing(viewer.selection.single()));
                assert_eq!(next_event(&events), json!({"kind":"focus", "on":true}));
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn new_text_ignores_a_held_tool_key_until_release() {
        gpui_platform::headless().run(|cx| {
            let launch = crate::Launch {
                source: crate::Source::Reply(Default::default()),
                board: Some("brd_notes".into()),
                no_recent: true,
            };
            let window = cx
                .open_window(gpui::WindowOptions::default(), |window, cx| {
                    super::super::open(launch, window, cx)
                })
                .unwrap();
            window
                .update(cx, |viewer, window, cx| {
                    let mut event = gpui::KeyDownEvent {
                        native_key_code: None,
                        keystroke: stroke("t"),
                        is_held: true,
                        prefer_character_input: false,
                    };
                    assert!(!viewer.answering.held(&event.keystroke, false));
                    let frame = Frame {
                        x: 0.,
                        y: 0.,
                        w: 240.,
                        h: 64.,
                    };
                    viewer.new_shape_text(frame, FIRST, window, cx);
                    assert_eq!(viewer.held(&event), None);
                    viewer.answering.key_up(&event.keystroke);
                    event.is_held = false;
                    assert_eq!(viewer.held(&event), Some(false));
                })
                .unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[test]
    fn a_new_text_shape_saves_the_caret_draft_in_one_create_and_refuses_empty_text() {
        let board = scene(vec![]);
        let frame = Frame {
            x: 10.,
            y: 12.,
            w: 160.,
            h: 64.,
        };
        let mut editor = NoteEditor::new(Subject::Shape, None, frame);
        assert!(matches!(editor.save(&board), Save::Unchanged));
        press(&mut editor, &["space"]);
        assert!(matches!(editor.save(&board), Save::Unchanged));
        press(
            &mut editor,
            &["backspace", "v", "m", "o", "t", "left", "r", "a"],
        );
        assert_eq!(press(&mut editor, &["ctrl-enter"]), [Typed::Save]);
        let Save::Write(action) = editor.save(&board) else {
            panic!("expected a text create")
        };
        assert_eq!(
            action,
            EditAction::CreateDrawing {
                frame,
                drawing: Drawing::Text("vmorat".into()),
                style: DrawingStyle::default(),
            }
        );
        editor.submit(&action);
        assert!(editor.saved(Some("obj_text")));
    }

    #[test]
    fn every_board_shortcut_types_edits_or_stays_in_the_editor() {
        let mut editor = NoteEditor::create([500., 300.]);
        let typed = press(
            &mut editor,
            &[
                "n",
                "e",
                "q",
                "b",
                "r",
                "1",
                "4",
                "h",
                "space",
                "home",
                "delete",
                "ctrl-z",
                "ctrl-shift-z",
                "ctrl-y",
                "cmd-z",
                "ctrl-k",
                "enter",
                "q",
                "enter",
                "x",
                "x",
                "backspace",
            ],
        );
        assert!(
            typed
                .iter()
                .all(|typed| matches!(typed, Typed::Changed | Typed::Kept)),
            "{typed:?}"
        );
        assert_eq!(
            editor.title.text(),
            "eqbr14h ",
            "Home and Delete edit the start of the title"
        );
        assert_eq!(editor.text.text(), "q\nx");
        assert_eq!(
            press(&mut editor, &["tab", "end", "backspace"])[2],
            Typed::Changed
        );
        assert_eq!(editor.title.text(), "eqbr14h");
        assert_eq!(press(&mut editor, &["ctrl-enter"]), [Typed::Save]);
        assert_eq!(press(&mut editor, &["cmd-enter"]), [Typed::Save]);
        assert_eq!(press(&mut editor, &["escape"]), [Typed::Cancel]);
        assert_eq!(editor.key(&stroke("y"), false, true), Typed::Kept);
        assert_eq!(editor.key(&stroke("escape"), false, true), Typed::Cancel);
        assert_eq!(editor.key(&stroke("tab"), true, false), Typed::Kept);
        assert_eq!(editor.title.text(), "eqbr14h");
        for paste in ["ctrl-v", "cmd-v", "ctrl-shift-v"] {
            assert_eq!(press(&mut editor, &[paste]), [Typed::Paste], "{paste}");
        }
        assert_eq!(editor.key(&stroke("ctrl-v"), false, true), Typed::Kept);
        assert_eq!(press(&mut editor, &["ctrl-alt-v"]), [Typed::Kept]);
    }

    #[test]
    fn a_new_note_is_centered_and_written_whole() {
        let mut editor = NoteEditor::create([500.4, 300.]);
        press(&mut editor, &["h", "i", "tab", "o", "k"]);
        assert_eq!(
            editor.save(&scene(vec![])),
            Save::Write(EditAction::CreateNote {
                frame: Frame {
                    x: 360.,
                    y: 220.,
                    w: 280.,
                    h: 160.
                },
                title: "hi".into(),
                markdown: "ok".into(),
            })
        );
    }

    #[test]
    fn an_edit_writes_only_what_changed_and_nothing_if_nothing_did() {
        let board = scene(vec![note(3, Some("Plan"), "first")]);
        let mut editor = edit(&board);
        assert_eq!((editor.title.text(), editor.field), ("Plan", Field::Text));
        assert_eq!(editor.save(&board), Save::Unchanged);
        press(&mut editor, &["x", "backspace"]);
        assert_eq!(editor.save(&board), Save::Unchanged);
        press(
            &mut editor,
            &["tab", "backspace", "backspace", "backspace", "backspace"],
        );
        assert_eq!(
            editor.save(&board),
            Save::Write(EditAction::Note {
                id: "obj_note".into(),
                rev: 3,
                title: Some(String::new()),
                markdown: None,
            })
        );
    }

    #[test]
    fn a_host_change_or_deletion_refuses_the_save_and_keeps_the_text() {
        let mut editor = edit(&scene(vec![note(3, None, "first")]));
        press(&mut editor, &["!"]);
        let changed = scene(vec![note(4, None, "agent's")]);
        assert_eq!(editor.save(&changed), Save::Stale(CHANGED));
        assert_eq!(editor.text.text(), "first!");
        assert_eq!(
            editor.save(&changed),
            Save::Write(EditAction::Note {
                id: "obj_note".into(),
                rev: 4,
                title: None,
                markdown: Some("first!".into()),
            }),
            "the second Save replaces the host's text"
        );
        assert_eq!(editor.save(&scene(vec![])), Save::Stale(GONE));
        // The host now lists only the start of a newer revision: the editor reads it again.
        let long = format!("{}…", "a".repeat(400));
        assert_eq!(
            editor.save(&scene(vec![note(5, None, &long)])),
            Save::Stale(REREAD)
        );
        assert_eq!(
            editor.save(&scene(vec![note(5, None, &long)])),
            Save::Stale(REREAD)
        );
        assert_eq!(editor.text.text(), "first!");
    }

    #[test]
    fn a_save_after_a_host_edit_writes_only_what_the_user_changed() {
        let opened = scene(vec![note(3, Some("Plan"), "first")]);
        let mut editor = edit(&opened);
        let renamed = scene(vec![note(4, Some("Agent's plan"), "first")]);
        assert_eq!(
            editor.save(&renamed),
            Save::Unchanged,
            "no text of the user's to save"
        );
        press(&mut editor, &["!"]);
        assert!(matches!(editor.save(&renamed), Save::Stale(_)));
        assert_eq!(
            editor.save(&renamed),
            Save::Write(EditAction::Note {
                id: "obj_note".into(),
                rev: 4,
                title: None,
                markdown: Some("first!".into()),
            }),
            "the agent's title stays"
        );
    }

    #[test]
    fn late_create_keeps_newer_typing_and_saves_it_to_the_created_note() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "old draft");
        let Save::Write(action) = editor.save(&scene(vec![])) else {
            panic!("new note should write");
        };
        editor.submit(&action);
        editor.commit_text(None, " EXTRA");
        let reopened = scene(vec![note(4, Some("old draft"), "")]);
        assert!(!editor.saved(Some("obj_note")));
        assert_eq!(editor.title.text(), "old draft EXTRA");
        assert_eq!(
            editor.save(&reopened),
            Save::Write(EditAction::Note {
                id: "obj_note".into(),
                rev: 4,
                title: Some("old draft EXTRA".into()),
                markdown: None,
            })
        );
    }

    #[test]
    fn late_update_keeps_newer_typing_but_unchanged_submission_closes() {
        let board = scene(vec![note(3, None, "old")]);
        let mut editor = edit(&board);
        editor.commit_text(None, " draft");
        let Save::Write(action) = editor.save(&board) else {
            panic!("changed note should write");
        };
        editor.submit(&action);
        editor.commit_text(None, " EXTRA");
        let refreshed = scene(vec![note(4, None, "old draft")]);
        assert_eq!(editor.late_verdict(6, &Ok(EditOutcome::Updated)), None);
        assert_eq!(
            editor.late_verdict(7, &Ok(EditOutcome::Updated)),
            Some(Finished::Saved(None))
        );
        assert!(!editor.saved(None));
        assert_eq!(editor.late_verdict(7, &Ok(EditOutcome::Updated)), None);
        let Save::Write(action) = editor.save(&refreshed) else {
            panic!("newer draft should write");
        };
        assert!(
            matches!(&action, EditAction::Note { rev: 4, markdown: Some(text), .. } if text == "old draft EXTRA")
        );
        editor.submit(&action);
        assert!(editor.saved(None));
    }

    #[test]
    fn conflict_retry_drops_fields_already_saved_by_the_host() {
        let original = scene(vec![note(3, Some("Plan"), "first")]);
        let mut editor = edit(&original);
        editor.commit_text(None, "!");
        editor.select(Field::Title);
        editor.commit_text(None, " A");
        let partially_saved = scene(vec![note(4, Some("Plan"), "first!")]);
        assert!(matches!(editor.save(&partially_saved), Save::Stale(_)));
        assert_eq!(
            editor.save(&partially_saved),
            Save::Write(EditAction::Note {
                id: "obj_note".into(),
                rev: 4,
                title: Some("Plan A".into()),
                markdown: None,
            })
        );
        let already_saved = scene(vec![note(5, Some("Plan A"), "first!")]);
        assert_eq!(editor.save(&already_saved), Save::Unchanged);
        assert_eq!(editor.save(&already_saved), Save::Unchanged);
    }

    #[test]
    fn input_handler_commits_unicode_once_to_the_active_field() {
        let mut editor = NoteEditor::create([0., 0.]);
        assert_eq!(editor.key(&stroke("a"), false, false), Typed::Input);
        assert!(
            editor.title.text().is_empty(),
            "key-down leaves insertion to GPUI"
        );
        assert!(editor.commit_text(None, "a"));
        assert_eq!(editor.title.text(), "a");
        editor.key(&stroke("tab"), false, false);
        assert!(editor.mark(None, "ni", None));
        assert!(editor.commit_text(Some(0..2), "你😀"));
        assert_eq!(editor.text.text(), "你😀");
        assert!(editor.composition.is_empty());
        assert!(editor.commit_text(Some(1..3), "好"));
        assert_eq!(editor.text.text(), "你好");
        assert_eq!(editor.title.text(), "a");
    }

    #[test]
    fn reconnect_clears_the_connection_notice_without_another_save() {
        let editor = NoteEditor::create([0., 0.]);
        let board = Some(scene(vec![]));
        assert!(
            editor
                .status(false, &Availability::Disconnected(String::new()), &board)
                .0
                .starts_with("Not connected")
        );
        assert!(
            editor
                .status(false, &Availability::Live, &board)
                .0
                .starts_with("Tab:")
        );
    }

    /// `markdown` as the host lists it: a long note's first 400 characters, then an ellipsis.
    fn listed(markdown: &str) -> String {
        let cut: String = markdown.chars().take(400).collect();
        if cut.len() == markdown.len() {
            cut
        } else {
            cut + "…"
        }
    }

    fn whole(rev: u64, title: &str, markdown: &str) -> Result<NoteText, TransportError> {
        Ok(NoteText {
            id: "obj_note".into(),
            rev,
            title: title.into(),
            markdown: markdown.into(),
        })
    }

    #[test]
    fn a_long_note_is_read_whole_before_anything_is_typed_and_saved_whole() {
        let long = "Ünïcödé line of a long note.\n".repeat(40);
        let board = scene(vec![note(5, Some("Plan"), &listed(&long))]);
        let mut editor = edit(&board);
        assert!(!editor.whole && editor.text.text().is_empty() && editor.waits());
        assert_eq!(editor.key(&stroke("x"), false, false), Typed::Kept);
        assert_eq!(editor.key(&stroke("ctrl-v"), false, false), Typed::Kept);
        assert_eq!(editor.key(&stroke("escape"), false, false), Typed::Cancel);
        assert_eq!(editor.start_read(), Some((0, FIRST, "obj_note".into())));
        assert_eq!(editor.start_read(), None, "one read at a time");
        assert!(!editor.finish_read(FIRST, whole(5, "Plan", &long)));
        assert!(editor.whole && !editor.waits());
        assert_eq!(
            (editor.title.text(), editor.text.text()),
            ("Plan", long.as_str())
        );
        assert_eq!(editor.save(&board), Save::Unchanged);
        assert_eq!(press(&mut editor, &["!"]), [Typed::Changed]);
        assert_eq!(
            editor.save(&board),
            Save::Write(EditAction::Note {
                id: "obj_note".into(),
                rev: 5,
                title: None,
                markdown: Some(long.clone() + "!"),
            }),
            "Save writes the whole note, not the start the host lists"
        );
        // A snapshot older than the read changes nothing.
        let older = scene(vec![note(4, Some("Plan"), &listed(&long))]);
        assert!(matches!(
            editor.save(&older),
            Save::Write(EditAction::Note { rev: 5, .. })
        ));
    }

    #[test]
    fn a_long_note_that_could_not_be_read_takes_no_typing_and_save_reads_it_again() {
        let long = "z".repeat(900);
        let board = scene(vec![note(5, None, &listed(&long))]);
        let mut editor = edit(&board);
        editor.start_read();
        assert!(!editor.finish_read(FIRST, Err(TransportError::Unsent)));
        assert!(!editor.whole && !editor.waits());
        assert_eq!(editor.notice.as_ref().map(|notice| notice.1), Some(ERROR));
        assert_eq!(editor.key(&stroke("x"), false, false), Typed::Kept);
        editor.reread(false);
        assert_eq!(editor.start_read(), Some((0, FIRST, "obj_note".into())));
        let refused = Err(TransportError::Server {
            code: "not_found".into(),
            message: "object obj_note".into(),
        });
        assert!(!editor.finish_read(FIRST, refused));
        assert_eq!(
            editor.notice.as_ref().map(|notice| notice.0.as_ref()),
            Some(GONE)
        );
    }

    #[test]
    fn a_long_note_that_changes_on_the_host_is_read_again_before_save_goes_over_it() {
        let (first, agents) = ("a".repeat(500), "b".repeat(500));
        let board = scene(vec![note(5, None, &listed(&first))]);
        let mut editor = edit(&board);
        editor.start_read();
        editor.finish_read(FIRST, whole(5, "", &first));
        press(&mut editor, &["!"]);
        let changed = scene(vec![note(6, None, &listed(&agents))]);
        assert_eq!(editor.save(&changed), Save::Stale(REREAD));
        editor.reread(true);
        assert!(editor.waits(), "Save waits for the read");
        editor.start_read();
        assert!(
            !editor.finish_read(FIRST, whole(6, "", &agents)),
            "a changed note waits for the user to save again"
        );
        assert_eq!(
            editor.notice.as_ref().map(|notice| notice.0.as_ref()),
            Some(CHANGED)
        );
        assert_eq!(editor.text.text(), first.clone() + "!");
        assert_eq!(
            editor.save(&changed),
            Save::Write(EditAction::Note {
                id: "obj_note".into(),
                rev: 6,
                title: None,
                markdown: Some(first + "!"),
            })
        );
    }

    #[test]
    fn a_late_save_of_a_long_note_is_read_back_and_the_newer_draft_saves_at_once() {
        let long = "c".repeat(450);
        let board = scene(vec![note(5, None, &listed(&long))]);
        let mut editor = edit(&board);
        editor.start_read();
        editor.finish_read(FIRST, whole(5, "", &long));
        editor.commit_text(None, " old");
        let Save::Write(action) = editor.save(&board) else {
            panic!("changed note should write");
        };
        editor.submit(&action);
        editor.commit_text(None, " new");
        assert!(!editor.saved(None), "the newer draft stays");
        let saved = scene(vec![note(6, None, &listed(&(long.clone() + " old")))]);
        assert_eq!(editor.save(&saved), Save::Stale(REREAD));
        editor.reread(true);
        editor.start_read();
        assert!(
            editor.finish_read(FIRST, whole(6, "", &(long.clone() + " old"))),
            "the host holds what the earlier save wrote: Save goes on"
        );
        assert_eq!(
            editor.save(&saved),
            Save::Write(EditAction::Note {
                id: "obj_note".into(),
                rev: 6,
                title: None,
                markdown: Some(long + " old new"),
            })
        );
    }

    #[test]
    fn a_delayed_read_cannot_supply_the_tail_of_a_restored_note() {
        let prefix = "x".repeat(400);
        let (old, restored) = (prefix.clone() + " old", prefix + " restored");
        let board = scene(vec![note(5, None, &listed(&restored))]);
        for reopened in [(FIRST.0, FIRST.1 + 1), (FIRST.0 + 1, FIRST.1)] {
            let mut editor = edit(&board);
            editor.start_read().unwrap();
            editor.observe_opening(reopened);
            editor.start_read().unwrap();
            editor.finish_read(FIRST, whole(5, "", &old));
            assert_eq!(editor.key(&stroke("x"), false, false), Typed::Kept);
            editor.finish_read(reopened, whole(5, "", &restored));
            editor.commit_text(None, "!");
            assert_eq!(
                editor.save(&board),
                Save::Write(EditAction::Note {
                    id: "obj_note".into(),
                    rev: 5,
                    title: None,
                    markdown: Some(restored.clone() + "!"),
                })
            );
        }
    }

    #[test]
    fn an_edited_draft_is_not_written_over_a_restored_same_revision_without_review() {
        let prefix = "x".repeat(400);
        let (old, restored) = (prefix.clone() + " old", prefix + " restored");
        let board = scene(vec![note(5, None, &listed(&restored))]);
        let mut editor = edit(&board);
        editor.start_read().unwrap();
        editor.finish_read(FIRST, whole(5, "", &old));
        editor.commit_text(None, "!");
        let reopened = (FIRST.0, FIRST.1 + 1);
        editor.observe_opening(reopened);
        assert_eq!(editor.save(&board), Save::Stale(REREAD));
        editor.reread(true);
        editor.start_read().unwrap();
        assert!(!editor.finish_read(reopened, whole(5, "", &restored)));
        assert_eq!(
            editor.notice.as_ref().map(|notice| notice.0.as_ref()),
            Some(CHANGED)
        );
        assert_eq!(editor.text.text(), old + "!");
    }

    #[test]
    fn a_late_save_verdict_keeps_a_paste_that_has_not_landed() {
        let board = scene(vec![note(3, None, "old")]);
        let mut editor = edit(&board);
        editor.commit_text(None, " draft");
        let Save::Write(action) = editor.save(&board) else {
            panic!("changed note should write");
        };
        editor.submit(&action);
        let paste = editor.paste();
        assert!(!editor.saved(None));
        editor.pasted(paste, Some(Pasted::new(" ⛄".into())));
        let saved = scene(vec![note(4, None, "old draft")]);
        assert_eq!(
            editor.save(&saved),
            Save::Write(EditAction::Note {
                id: "obj_note".into(),
                rev: 4,
                title: None,
                markdown: Some("old draft ⛄".into()),
            })
        );
    }

    #[test]
    fn switching_tabs_keeps_the_note_draft_but_not_a_paste_from_the_old_session() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "unsaved title");
        press(&mut editor, &["ctrl-a"]);
        let original_paste = editor.paste();
        editor.park();
        editor.resume(42);
        assert!(!editor.pasted(original_paste, Some(Pasted::new("late paste".into()))));
        assert_eq!(editor.title.text(), "unsaved title");
    }

    /// A paste that waits, then two Backspaces and `XY`: the keys do as they would had the paste
    /// landed at once, so the Backspaces erase what it brings and the `b` before it.
    #[test]
    fn keys_after_a_waiting_paste_do_as_they_would_had_it_landed_at_once() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "ab");
        let paste = editor.paste();
        press(&mut editor, &["backspace", "backspace"]);
        assert_eq!(editor.title.text(), "", "the Backspaces erase what shows");
        editor.commit_text(None, "XY");
        editor.pasted(paste, Some(Pasted::new("⛄".into())));
        assert_eq!(editor.title.text(), "aXY");

        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "a😀");
        let paste = editor.paste();
        editor.commit_text(None, "z");
        editor.commit_text(Some(1..3), "ñ");
        editor.pasted(paste, Some(Pasted::new("⛄".into())));
        assert_eq!(editor.title.text(), "añ⛄z");
    }

    #[test]
    fn deferred_save_requires_a_successful_paste_and_no_intervening_edit() {
        let board = scene(vec![]);
        let mut editor = NoteEditor::create([0., 0.]);
        let paste = editor.paste();
        assert!(editor.defer_save());
        assert!(!editor.paste_save_ready());
        editor.pasted(paste, Some(Pasted::new("yes".into())));
        assert!(editor.paste_save_ready());
        assert!(
            matches!(editor.save(&board), Save::Write(EditAction::CreateNote { title, .. }) if title == "yes")
        );

        let paste = editor.paste();
        assert!(editor.defer_save());
        editor.pasted(paste, None);
        assert!(!editor.paste_save_ready());
        assert_eq!(editor.title.text(), "yes");
        // Too long for a note, but a title takes the start of its first line.
        let paste = editor.paste();
        assert!(editor.defer_save());
        let long = format!("!\n{}", "x".repeat(NOTE_BYTES));
        editor.pasted(paste, Some(Pasted::new(long)));
        assert!(editor.paste_save_ready());
        assert_eq!(editor.title.text(), "yes!");

        let paste = editor.paste();
        assert!(editor.defer_save());
        editor.commit_text(None, "!");
        editor.pasted(paste, Some(Pasted::new("?".into())));
        assert!(!editor.paste_save_ready());
        assert_eq!(editor.title.text(), "yes!?!");
    }

    #[test]
    fn a_paste_lands_where_it_was_asked_for_as_one_change() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "ab");
        let first = editor.paste();
        assert!(editor.waits(), "Save waits for the clipboard");
        editor.commit_text(None, "cd");
        let version = editor.draft_version;
        assert!(editor.pasted(first, Some(Pasted::new("X\r\nY".into()))));
        assert_eq!(editor.title.text(), "abXcd", "a title takes the first line");
        assert_eq!(editor.draft_version, version + 1);
        assert!(!editor.waits());
        assert!(!editor.pasted(first, Some(Pasted::new("again".into()))));

        // Two pastes in the text land in the order asked for, whichever the clipboard answers first.
        press(&mut editor, &["tab"]);
        let (one, two) = (editor.paste(), editor.paste());
        editor.commit_text(None, "!");
        assert!(editor.pasted(two, Some(Pasted::new("2".into()))));
        assert!(editor.pasted(one, Some(Pasted::new("1".into()))));
        assert_eq!(editor.text.text(), "12!");
        assert_eq!(editor.title.text(), "abXcd");

        // An empty clipboard brings nothing; Backspace after a paste that waits erases what it
        // brings, then what comes before it, as it would had the paste landed at once.
        let empty = editor.paste();
        assert!(editor.pasted(empty, None));
        let late = editor.paste();
        press(&mut editor, &["backspace", "backspace"]);
        assert!(editor.pasted(late, Some(Pasted::new("é".into()))));
        assert_eq!(editor.text.text(), "12");
        let lines = editor.paste();
        assert!(editor.pasted(lines, Some(Pasted::new("X\r\nY".into()))));
        assert_eq!(editor.text.text(), "12X\nY", "a text takes every line");
    }

    #[test]
    fn a_paste_past_what_a_note_holds_is_refused_and_says_why() {
        let mut editor = NoteEditor::create([0., 0.]);
        press(&mut editor, &["tab"]);
        editor.commit_text(None, "keep");
        let paste = editor.paste();
        assert!(editor.pasted(paste, Some(Pasted::new("x".repeat(NOTE_BYTES)))));
        assert_eq!(editor.text.text(), "keep");
        assert!(
            editor
                .notice
                .as_ref()
                .is_some_and(|notice| notice.0.starts_with("Too long to paste"))
        );
        let paste = editor.paste();
        assert!(editor.pasted(paste, Some(Pasted::new("y".repeat(NOTE_BYTES + 1)))));
        assert_eq!(editor.text.text(), "keep");
        let paste = editor.paste();
        assert!(editor.pasted(paste, Some(Pasted::new("y".repeat(NOTE_BYTES - 4)))));
        assert_eq!(editor.text.len(), NOTE_BYTES);
    }

    #[test]
    fn altgr_types_its_character_and_a_ctrl_alt_chord_stays_kept() {
        let altgr = |key: &str, text: &str| gpui::KeyDownEvent {
            native_key_code: None,
            keystroke: Keystroke {
                modifiers: gpui::Modifiers {
                    control: true,
                    alt: true,
                    ..Default::default()
                },
                key: key.into(),
                key_char: Some(text.into()),
            },
            is_held: false,
            prefer_character_input: true,
        };
        let mut editor = NoteEditor::create([0., 0.]);
        for (key, text) in [("e", "€"), ("q", "@"), ("v", "@"), ("enter", "\r")] {
            let event = altgr(key, text);
            assert_eq!(
                editor.key(&event.keystroke, false, false),
                Typed::Kept,
                "{key}"
            );
            let typed = crate::answering::typed_key(&event);
            let expected = if key == "enter" {
                Typed::Kept
            } else {
                Typed::Input
            };
            assert_eq!(editor.key(&typed, false, false), expected, "{key}");
        }
        assert!(editor.commit_text(None, "€@"));
        assert_eq!(editor.title.text(), "€@");
    }

    /// The reply to a long note's read comes while the board is briefly unavailable, and the
    /// board comes back, revalidated, at the same opening, which asks for no read of its own. The
    /// read is not left on its way: it starts again, and the note opens whole.
    #[test]
    fn a_read_whose_reply_comes_while_the_board_is_unavailable_starts_again_once_it_is_back() {
        let long = "Ünïcödé line of a long note.\n".repeat(30);
        let mut board = scene(vec![note(5, Some("Plan"), &listed(&long))]);
        board.epoch = FIRST.1;
        let board = Some(board);
        // The opening an edit goes to, as the viewer finds it for a read's reply.
        let now = |availability: &Availability| {
            editable(availability, &board).map(|scene| (FIRST.0, scene.epoch))
        };
        let live = Availability::Live;
        let unavailable = Availability::Unavailable("board unavailable".into());
        let mut editor = edit(board.as_ref().unwrap());
        assert_eq!(now(&live), Some(FIRST));
        assert_eq!(editor.start_read(), Some((0, FIRST, "obj_note".into())));
        assert!(!editor.read_reply(now(&unavailable), FIRST, whole(5, "Plan", &long)));
        assert_eq!(editor.read, Read::Wanted);
        assert!(!editor.whole && editor.waits());
        // Unavailable, then Revalidated, then Live, at the same opening.
        editor.observe_opening(now(&live).unwrap());
        assert_eq!(
            editor.start_read(),
            Some((0, FIRST, "obj_note".into())),
            "the read starts again"
        );
        assert!(!editor.read_reply(now(&live), FIRST, whole(5, "Plan", &long)));
        assert!(editor.whole && !editor.waits());
        assert_eq!(
            (editor.title.text(), editor.text.text()),
            ("Plan", long.as_str())
        );

        // A reply for an earlier opening leaves the read for the board's opening now alone.
        let reopened = (FIRST.0 + 1, FIRST.1);
        editor.reread(false);
        editor.start_read().unwrap();
        editor.observe_opening(reopened);
        assert_eq!(editor.start_read(), Some((0, reopened, "obj_note".into())));
        assert!(!editor.read_reply(Some(reopened), FIRST, whole(5, "Plan", &long)));
        assert_eq!(editor.read, Read::Reading(reopened));
    }

    /// Save pressed while a paste waits, whose paste lands while the board is briefly unavailable,
    /// sends nothing and is over: once the board is back, the editor does not say that it saves
    /// after the paste, and a read or a verdict that comes in does not save unasked.
    #[test]
    fn a_save_after_a_paste_that_lands_while_the_board_is_unavailable_is_over() {
        let board = Some(scene(vec![]));
        let unavailable = Availability::Unavailable("board unavailable".into());
        let mut editor = NoteEditor::create([0., 0.]);
        let paste = editor.paste();
        assert!(editor.defer_save());
        assert_eq!(
            editor.status(false, &Availability::Live, &board).0,
            "Saving after paste…"
        );
        assert!(editor.pasted(paste, Some(Pasted::new("yes".into()))));
        assert!(editor.paste_save_ready());
        // The viewer's Save finds no board that can take an edit.
        assert!(editable(&unavailable, &board).is_none());
        editor.unsent();
        assert!(!editor.paste_save_ready());
        let (status, _) = editor.status(false, &Availability::Live, &board);
        assert!(status.starts_with("Tab:"), "{status}");
        assert!(
            matches!(editor.save(board.as_ref().unwrap()), Save::Write(EditAction::CreateNote { title, .. }) if title == "yes"),
            "Save is the user's again"
        );
    }

    /// A Save that waits on a read of a long note, and then finds no board that can take an
    /// edit, is over: the read, once it comes back, does not save unasked.
    #[test]
    fn a_save_waiting_on_a_read_is_over_once_it_finds_no_board() {
        let long = "c".repeat(450);
        let board = scene(vec![note(5, None, &listed(&long))]);
        let mut editor = edit(&board);
        editor.start_read();
        editor.finish_read(FIRST, whole(5, "", &long));
        editor.commit_text(None, " old");
        let Save::Write(action) = editor.save(&board) else {
            panic!("changed note should write");
        };
        editor.submit(&action);
        editor.commit_text(None, " new");
        assert!(!editor.saved(None), "the newer draft stays");
        let saved = scene(vec![note(6, None, &listed(&(long.clone() + " old")))]);
        assert_eq!(editor.save(&saved), Save::Stale(REREAD));
        editor.reread(true);
        // The viewer's Save finds no board that can take an edit.
        editor.unsent();
        editor.start_read();
        assert!(
            !editor.finish_read(FIRST, whole(6, "", &(long.clone() + " old"))),
            "the read does not save unasked"
        );
        assert!(
            matches!(editor.save(&saved), Save::Write(EditAction::Note { rev: 6, markdown: Some(text), .. }) if text == long + " old new"),
            "Save is the user's again"
        );
    }

    #[test]
    fn keys_move_the_caret_select_and_edit_in_the_middle_of_the_text() {
        let (word_left, word_erase) = if cfg!(target_os = "macos") {
            ("alt-left", "alt-backspace")
        } else {
            ("ctrl-left", "ctrl-backspace")
        };
        let board = scene(vec![note(3, Some("Plan"), "àlpha gamma\nsecond liné")]);
        let mut editor = edit(&board);
        assert_eq!(
            editor.text.caret(),
            editor.text.len(),
            "the caret starts at the end"
        );
        press(&mut editor, &["up", word_left, "b", "i", "g", "space"]);
        assert_eq!(editor.text.text(), "àlpha big gamma\nsecond liné");
        let select = ["shift-right"; 5];
        press(&mut editor, &["home"]);
        press(&mut editor, &select);
        assert_eq!(editor.text.selected(), "àlpha");
        press(&mut editor, &["x", "delete"]);
        assert_eq!(editor.text.text(), "xbig gamma\nsecond liné");
        press(&mut editor, &["down", "end", "backspace", word_erase]);
        assert_eq!(editor.text.text(), "xbig gamma\nsecond ");
        assert_eq!(
            press(&mut editor, &["ctrl-a", "ctrl-c"])[1],
            Typed::Copy("xbig gamma\nsecond ".into()),
            "Copy leaves the text"
        );
        assert_eq!(editor.text.text(), "xbig gamma\nsecond ");
        let typed = press(&mut editor, &["ctrl-x"]);
        let [Typed::Cut(text, cut)] = typed.as_slice() else {
            panic!("Cut took nothing: {typed:?}");
        };
        assert_eq!(text, "xbig gamma\nsecond ", "Cut takes what is selected");
        assert_eq!(editor.text.text(), "");
        assert!(
            editor.cut_back(*cut, None) && !editor.waits(),
            "the clipboard took it"
        );
        assert_eq!(
            press(&mut editor, &["ctrl-c"]),
            [Typed::Changed],
            "nothing to copy"
        );
        press(&mut editor, &["tab", "shift-home", "q"]);
        assert_eq!(
            editor.save(&board),
            Save::Write(EditAction::Note {
                id: "obj_note".into(),
                rev: 3,
                title: Some("q".into()),
                markdown: Some(String::new()),
            })
        );
    }

    #[test]
    fn a_paste_replaces_what_is_selected_and_a_refused_one_keeps_the_selection() {
        let mut editor = NoteEditor::create([0., 0.]);
        press(&mut editor, &["tab"]);
        editor.commit_text(None, "one two");
        press(&mut editor, &["shift-left", "shift-left", "shift-left"]);
        let paste = editor.paste();
        assert!(editor.pasted(paste, Some(Pasted::new("2".into()))));
        assert_eq!(editor.text.text(), "one 2");
        assert_eq!(
            editor.text.selection(),
            5..5,
            "the caret is after what landed"
        );
        press(&mut editor, &["shift-home"]);
        let paste = editor.paste();
        assert!(editor.pasted(paste, Some(Pasted::new("y".repeat(NOTE_BYTES + 1)))));
        assert_eq!(editor.text.text(), "one 2");
        assert_eq!(
            (editor.text.selection(), editor.text.reversed()),
            (0..5, true)
        );
        let paste = editor.paste();
        assert!(editor.pasted(paste, Some(Pasted::new("y".repeat(NOTE_BYTES)))));
        assert_eq!(editor.text.len(), NOTE_BYTES, "what it replaces makes room");
    }

    fn object(id: &str, kind: &str, rev: u64, props: Value) -> Value {
        json!({
            "id": id, "type": kind, "z": 2, "rev": rev,
            "frame": {"x": 0, "y": 0, "w": 200, "h": 120}, "props": props
        })
    }

    #[test]
    fn a_group_title_saves_with_enter_and_writes_only_the_title() {
        let group = |rev, title: &str| {
            object(
                "obj_group",
                "group",
                rev,
                json!({"members": ["obj_note"], "title": title}),
            )
        };
        let board = scene(vec![note(3, None, "first"), group(2, "Team")]);
        let object = board.object("obj_group").unwrap();
        assert_eq!(Subject::of(object), Some(Subject::Group));
        let mut editor = NoteEditor::edit(object, Subject::Group, FIRST);
        assert_eq!((editor.title.text(), editor.field), ("Team", Field::Title));
        assert_eq!(
            press(&mut editor, &["tab"]),
            [Typed::Kept],
            "a group has no text"
        );
        assert_eq!(press(&mut editor, &["enter"]), [Typed::Save]);
        assert_eq!(editor.save(&board), Save::Unchanged);
        press(&mut editor, &["ctrl-a", "q", "1"]);
        let Save::Write(rename) = editor.save(&board) else {
            panic!("a new title should write");
        };
        assert_eq!(
            rename,
            EditAction::Label {
                id: "obj_group".into(),
                rev: 2,
                prop: "title",
                text: "q1".into(),
            }
        );
        editor.submit(&rename);
        assert_eq!(editor.sent.as_ref().unwrap().notice, "Group renamed.");
        editor.sent = None;
        // Renamed on the host since: the first Save says so, and the second replaces it.
        let renamed = scene(vec![note(3, None, "first"), group(3, "Agents")]);
        assert_eq!(editor.save(&renamed), Save::Stale(CHANGED));
        assert!(matches!(
            editor.save(&renamed),
            Save::Write(EditAction::Label {
                rev: 3,
                prop: "title",
                ..
            })
        ));
        assert_eq!(
            editor.save(&scene(vec![note(3, None, "first")])),
            Save::Stale(GONE)
        );
    }

    #[test]
    fn only_rect_ellipse_and_text_shapes_can_edit_their_labels() {
        let board = scene(vec![
            object(
                "obj_box",
                "shape",
                4,
                json!({"kind": "rect", "text": "Box label"}),
            ),
            object(
                "obj_ink",
                "shape",
                1,
                json!({"kind": "ink", "points": [[0, 0], [5, 5]]}),
            ),
            object(
                "obj_diamond",
                "shape",
                1,
                json!({"kind": "diamond", "text": "old"}),
            ),
            object("obj_ellipse", "shape", 1, json!({"kind": "ellipse"})),
            object("obj_text", "shape", 1, json!({"kind": "text"})),
        ]);
        assert_eq!(Subject::of(board.object("obj_ink").unwrap()), None);
        assert_eq!(Subject::of(board.object("obj_diamond").unwrap()), None);
        for id in ["obj_ellipse", "obj_text"] {
            assert_eq!(Subject::of(board.object(id).unwrap()), Some(Subject::Shape));
        }
        let object = board.object("obj_box").unwrap();
        assert_eq!(Subject::of(object), Some(Subject::Shape));
        let mut editor = NoteEditor::edit(object, Subject::Shape, FIRST);
        assert_eq!(
            (editor.text.text(), editor.field),
            ("Box label", Field::Text)
        );
        assert_eq!(
            press(&mut editor, &["tab"]),
            [Typed::Kept],
            "a shape has no title"
        );
        press(&mut editor, &["enter", "x"]);
        assert_eq!(press(&mut editor, &["ctrl-enter"]), [Typed::Save]);
        let Save::Write(action) = editor.save(&board) else {
            panic!("new text should write");
        };
        assert_eq!(
            action,
            EditAction::Label {
                id: "obj_box".into(),
                rev: 4,
                prop: "text",
                text: "Box label\nx".into(),
            }
        );
        editor.submit(&action);
        assert_eq!(editor.sent.as_ref().unwrap().notice, "Text saved.");
    }

    /// A paste over `am` in `Team` waits; Left, then `!`: `!` stays, before what the paste
    /// replaces. With `m` selected, typing `m` then `!` gives `Team!`.
    #[test]
    fn typing_at_the_start_of_a_waiting_paste_stays_and_retyping_a_selection_goes_past_it() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "Team");
        press(&mut editor, &["shift-left", "shift-left"]);
        let paste = editor.paste();
        press(&mut editor, &["left"]);
        assert!(editor.commit_text(None, "!"));
        assert!(editor.pasted(paste, Some(Pasted::new("X".into()))));
        assert_eq!(editor.title.text(), "Te!X");
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "Team");
        press(&mut editor, &["shift-left"]);
        assert!(editor.commit_text(None, "m") && editor.commit_text(None, "!"));
        assert_eq!(editor.title.text(), "Team!");
    }

    /// A Cut's text stays gone once the clipboard takes it, and a Save that waited for it goes on;
    /// if the clipboard does not take it, it comes back where it was cut from, as though the
    /// clipboard had refused it at once, before what was typed after End since, and the Save that
    /// waited is not sent.
    #[test]
    fn a_cut_whose_text_the_clipboard_does_not_take_comes_back() {
        let board = Some(scene(vec![]));
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "keep this");
        press(&mut editor, &["shift-left"; 4]);
        let typed = press(&mut editor, &["ctrl-x"]);
        let [Typed::Cut(text, cut)] = typed.as_slice() else {
            panic!("Ctrl+X cuts, not {typed:?}");
        };
        assert_eq!((text.as_str(), editor.title.text()), ("this", "keep "));
        assert!(editor.waits(), "Save waits to hear of the Cut");
        let (status, _) = editor.status(false, &Availability::Live, &board);
        assert!(status.starts_with("Tab:"), "{status}");
        press(&mut editor, &["end"]);
        assert!(editor.commit_text(None, "!"));
        assert!(editor.defer_save());
        assert!(editor.cut_back(*cut, Some(text.clone())));
        assert_eq!(editor.title.text(), "keep this!");
        assert!(!editor.paste_save_ready() && !editor.waits());
        press(&mut editor, &["shift-left"]);
        let typed = press(&mut editor, &["ctrl-x"]);
        let [Typed::Cut(_, cut)] = typed.as_slice() else {
            panic!("Ctrl+X cuts, not {typed:?}");
        };
        assert!(editor.defer_save());
        assert!(editor.cut_back(*cut, None));
        assert_eq!(editor.title.text(), "keep this");
        assert!(editor.paste_save_ready());
        assert!(!editor.cut_back(*cut, None), "a Cut is heard of once");
    }

    /// `abcX`, then `c`, `b` and `a` each cut from the right while the clipboard is slow, and the
    /// note filled up meanwhile: the note keeps the room of the Cuts' text, which comes back whole,
    /// in the order of the text, whichever the clipboard refuses first.
    #[test]
    fn refused_cuts_come_back_whole_in_order_into_the_room_the_note_kept_for_them() {
        let mut editor = NoteEditor::create([0., 0.]);
        press(&mut editor, &["tab"]);
        editor.commit_text(None, "abcX");
        press(&mut editor, &["left"]);
        let mut cuts = Vec::new();
        for _ in 0..3 {
            let typed = press(&mut editor, &["shift-left", "ctrl-x"]);
            let [.., Typed::Cut(text, cut)] = typed.as_slice() else {
                panic!("Ctrl+X cuts, not {typed:?}");
            };
            cuts.push((text.clone(), *cut));
        }
        assert_eq!(editor.text.text(), "X");
        press(&mut editor, &["end"]);
        editor.commit_text(None, &"x".repeat(NOTE_BYTES - 4));
        assert_eq!(editor.text.len(), NOTE_BYTES - 3);
        editor.commit_text(None, "y");
        assert_eq!(
            editor.text.len(),
            NOTE_BYTES - 3,
            "the Cuts keep their room"
        );
        for index in [1, 2, 0] {
            let (text, cut) = &cuts[index];
            assert!(editor.cut_back(*cut, Some(text.clone())));
        }
        assert_eq!(editor.text.len(), NOTE_BYTES);
        assert!(editor.text.text().starts_with("abcXx"));
    }

    /// A group's title takes only the first line of a paste, at most 1 KiB of it, before it counts
    /// what the paste brings: a second paste asked for with it lands after what the first brought,
    /// not after all that the clipboard held.
    #[test]
    fn a_title_takes_only_the_first_line_of_a_paste() {
        let group = object(
            "obj_group",
            "group",
            2,
            json!({"members": ["obj_note"], "title": "Team"}),
        );
        let board = scene(vec![note(3, None, "first"), group]);
        let object = board.object("obj_group").unwrap();
        let mut editor = NoteEditor::edit(object, Subject::Group, FIRST);
        press(&mut editor, &["ctrl-a"]);
        let (one, two) = (editor.paste(), editor.paste());
        let held = format!("first\r\n{}", "x".repeat(1100));
        assert!(editor.pasted(one, Some(Pasted::new(held.clone()))));
        assert!(editor.pasted(two, Some(Pasted::new(held))));
        assert_eq!(editor.title.text(), "firstfirst");
        assert!(matches!(
            editor.save(&board),
            Save::Write(EditAction::Label { prop: "title", text, .. }) if text == "firstfirst"
        ));
        press(&mut editor, &["ctrl-a"]);
        let paste = editor.paste();
        assert!(editor.pasted(paste, Some(Pasted::new("é".repeat(600)))));
        assert_eq!(editor.title.text(), "é".repeat(512));
        press(&mut editor, &["ctrl-a"]);
        let paste = editor.paste();
        assert!(editor.pasted(paste, Some(Pasted::new("\nsecond".into()))));
        assert_eq!(
            (editor.title.len(), editor.title.selection()),
            (1024, 0..1024),
            "an empty first line brings nothing"
        );
    }

    /// What an input method composes over a selection shows in its place, but replaces it only
    /// once it commits: composing nothing, stopping, or committing nothing over it, as X11 does
    /// when the window loses the keyboard in the middle of a composition, shows the selection
    /// again, text and all.
    #[test]
    fn a_composition_over_a_selection_replaces_it_only_once_it_commits() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "Team");
        press(&mut editor, &["shift-left", "shift-left"]);
        let version = editor.draft_version;
        assert!(editor.mark(None, "か", None));
        assert_eq!(
            (editor.title.text(), editor.title.selection()),
            ("Team", 2..4)
        );
        assert_eq!(editor.visible_input(), "Teか");
        assert!(editor.mark(None, "かな", None));
        assert!(editor.mark(None, "", None), "the input method cancels");
        assert_eq!(editor.visible_input(), "Team");
        assert!(editor.mark(None, "か", None) && editor.unmark());
        assert_eq!(
            (editor.visible_input().as_ref(), editor.title.selection()),
            ("Team", 2..4)
        );
        // A dead key's accent, which X11 deletes as the window loses the keyboard.
        assert!(editor.mark(None, "´", None));
        let composed = editor.marked_range();
        assert_eq!(composed, Some(2..3));
        assert!(editor.commit_text(composed, ""));
        assert_eq!(
            (editor.visible_input().as_ref(), editor.title.selection()),
            ("Team", 2..4)
        );
        assert!(editor.mark(None, "´", None) && editor.commit_text(None, ""));
        assert_eq!(editor.title.text(), "Team");
        assert_eq!(editor.draft_version, version, "composing changed no draft");
        assert!(editor.mark(None, "かな", None));
        assert!(editor.commit_text(Some(2..4), "家"));
        assert_eq!(
            (editor.title.text(), editor.title.selection()),
            ("Te家", 5..5)
        );
        press(&mut editor, &["shift-left"]);
        assert!(editor.mark(None, "ぞ", None) && editor.commit_text(None, "族"));
        assert_eq!(editor.title.text(), "Te族");
    }

    /// An input method that says where it composes, and where its caret or selection goes in what
    /// it composes, as macOS does, has both; and what it composes never splits a line break.
    #[test]
    fn a_composition_goes_where_the_input_method_says_with_its_caret_where_it_says() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "abcd");
        assert!(editor.mark(Some(1..3), "ばら", Some(1..2)));
        assert_eq!(editor.visible_input(), "aばらd");
        assert_eq!(editor.marked_range(), Some(1..3));
        assert_eq!(editor.composing().map(|composing| composing.caret), Some(6));
        assert_eq!(editor.composition.selection(), Some(1..2));
        assert!(editor.commit_text(None, "薔薇"));
        assert_eq!(editor.title.text(), "a薔薇d");
        press(&mut editor, &["tab"]);
        editor.commit_text(None, "one");
        press(&mut editor, &["enter"]);
        editor.commit_text(None, "two");
        assert_eq!(editor.text.text(), "one\ntwo");
        // `\r\n` is one break: an input method that names its inside composes at its edge.
        editor.text.set("one\r\ntwo".into());
        assert!(editor.mark(Some(4..4), "x", None));
        assert!(editor.commit_text(None, "x"));
        assert_eq!(editor.text.text(), "onex\r\ntwo");
    }

    /// An input method that names part of what it composes, as Windows' and macOS' do as they
    /// convert a phrase, composes over only that part: what it composed around it stays composed,
    /// and goes in place of what it replaces once it commits. Windows names the part from the
    /// field's start, and AppKit from the start of what is composed: each way is tried as it is
    /// named, whatever platform runs the test.
    #[test]
    fn a_composition_over_part_of_what_is_composed_keeps_the_rest_composed() {
        for relative in [false, true] {
            // `range` of the field as it shows, as the platform names it while what is composed
            // starts at `start`.
            let named = |range: Range<usize>, start: usize| {
                if relative {
                    range.start - start..range.end - start
                } else {
                    range
                }
            };
            let mut editor = NoteEditor::create([0., 0.]);
            assert!(editor.mark_in(None, "abc", None, relative));
            assert!(editor.mark_in(Some(named(1..2, 0)), "X", None, relative));
            assert_eq!(editor.visible_input(), "aXc", "relative: {relative}");
            assert!(editor.commit_text(None, "aXc"));
            assert_eq!(editor.title.text(), "aXc");
            let mut editor = NoteEditor::create([0., 0.]);
            editor.commit_text(None, "<>");
            press(&mut editor, &["left"]);
            assert!(editor.mark_in(None, "abc", None, relative));
            assert_eq!(editor.visible_input(), "<abc>");
            assert!(editor.mark_in(Some(named(2..3, 1)), "X", None, relative));
            assert_eq!(editor.visible_input(), "<aXc>", "relative: {relative}");
            assert_eq!(editor.marked_range(), Some(1..4));
            assert_eq!(editor.composing().map(|composing| composing.caret), Some(2));
            // Nothing over its start leaves the rest; text next to its end, with the caret it
            // names.
            assert!(editor.mark_in(Some(named(1..2, 1)), "", None, relative));
            assert_eq!(editor.visible_input(), "<Xc>", "relative: {relative}");
            assert!(editor.mark_in(Some(named(3..3, 1)), "dé", Some(1..1), relative));
            assert_eq!(editor.visible_input(), "<Xcdé>", "relative: {relative}");
            assert_eq!(editor.composition.selection(), Some(3..3));
            // Nothing over all of it cancels it: the field is as it was.
            assert!(editor.mark_in(Some(named(1..5, 1)), "", None, relative));
            assert_eq!(editor.visible_input(), "<>", "relative: {relative}");
            assert_eq!(editor.marked_range(), None);
        }
        // Over its start and what comes before it, which only a range from the field's start can
        // name, it goes in place of both.
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "<>");
        press(&mut editor, &["left"]);
        assert!(editor.mark_in(None, "abc", None, false));
        assert!(editor.mark_in(Some(0..2), "Y", None, false));
        assert_eq!(editor.visible_input(), "Ybc>");
        assert!(editor.commit_text(None, "Ybc"));
        assert_eq!(editor.title.text(), "Ybc>");
    }

    /// `abc`, a paste asked for after `a` while the clipboard is slow, then `bc` cut, and Save
    /// while both wait. The clipboard refuses the Cut's text before the paste lands: the text is
    /// back at once, as though it had been refused at once, the editor says so, and the Save
    /// that waited is not sent, even once the paste lands, `aPbc`: the user sees the text first,
    /// and a second Save sends it.
    #[test]
    fn a_save_while_a_refused_cut_waits_to_come_back_is_not_sent_once_it_does() {
        let board = scene(vec![note(3, None, "abc")]);
        let mut editor = edit(&board);
        press(&mut editor, &["home", "right"]);
        let paste = editor.paste();
        press(&mut editor, &["shift-end"]);
        let typed = press(&mut editor, &["ctrl-x"]);
        let [Typed::Cut(text, cut)] = typed.as_slice() else {
            panic!("Ctrl+X cuts, not {typed:?}");
        };
        assert_eq!((text.as_str(), editor.text.text()), ("bc", "a"));
        assert!(editor.defer_save());
        assert!(editor.cut_back(*cut, Some(text.clone())));
        assert_eq!(editor.text.text(), "abc", "the Cut's text is back at once");
        let back = |editor: &NoteEditor| {
            editor
                .notice
                .as_ref()
                .is_some_and(|(notice, _)| notice.ends_with("it is back."))
        };
        assert!(back(&editor));
        assert!(editor.pasted(paste, Some(Pasted::new("P".into()))));
        assert_eq!(editor.text.text(), "aPbc");
        assert!(
            !editor.paste_save_ready(),
            "the Save that waited is not sent"
        );
        assert!(back(&editor));
        assert!(matches!(
            editor.save(&board),
            Save::Write(EditAction::Note { markdown: Some(text), .. }) if text == "aPbc"
        ));
    }

    /// A note that the host holds longer than typing may make one, 1,048,577 bytes, all cut while
    /// the clipboard is slow: neither `!` nor a paste of `y` shows while its text may come back,
    /// and nor says it has no room, which is for the Cut's answer to settle. Taken or refused,
    /// `!` goes in place of all of it, as it would had the clipboard answered at once, and `y`
    /// after it: `!y`.
    #[test]
    fn a_note_longer_than_typing_makes_shows_nothing_typed_while_its_cut_text_may_come_back() {
        let long = "x".repeat(NOTE_BYTES + 1);
        let board = scene(vec![note(3, None, &long)]);
        for refused in [false, true] {
            let mut editor = edit(&board);
            assert_eq!(editor.text.text(), long);
            let typed = press(&mut editor, &["ctrl-a", "ctrl-x"]);
            let [.., Typed::Cut(text, cut)] = typed.as_slice() else {
                panic!("Ctrl+X cuts, not {typed:?}");
            };
            assert!(editor.text.text().is_empty());
            editor.commit_text(None, "!");
            assert!(editor.text.text().is_empty(), "`!` shows no room yet");
            let paste = editor.paste();
            assert!(editor.pasted(paste, Some(Pasted::new("y".into()))));
            assert!(editor.text.text().is_empty(), "nor does `y`");
            assert_eq!(editor.notice, None);
            assert!(editor.cut_back(*cut, refused.then(|| text.clone())));
            assert_eq!(editor.text.text(), "!y", "refused: {refused}");
            assert!(editor.waiting(Field::Text).is_empty());
        }
    }

    /// A note of 1 MiB that ends `aB`: `B` cut while the clipboard is slow, then Shift+Left and a
    /// paste of `P` over the `a` it selects, which fits while the Cut's text is gone. Once the
    /// clipboard refuses the Cut, `B` stays selected, so Shift+Left selects nothing, and `P` no
    /// longer fits: one answer brings the Cut's text back and refuses the paste, and the editor
    /// says both, the text back first.
    #[test]
    fn an_answer_that_brings_a_cut_back_and_refuses_a_paste_says_both() {
        let full = format!("{}aB", "x".repeat(NOTE_BYTES - 2));
        let board = scene(vec![note(3, None, &full)]);
        let mut editor = edit(&board);
        let typed = press(
            &mut editor,
            &["left", "shift-right", "ctrl-x", "shift-left"],
        );
        let [.., Typed::Cut(text, cut), _] = typed.as_slice() else {
            panic!("Ctrl+X cuts, not {typed:?}");
        };
        assert_eq!(text, "B");
        let paste = editor.paste();
        assert!(editor.pasted(paste, Some(Pasted::new("P".into()))));
        assert!(editor.text.text().ends_with("xP"));
        assert_eq!(editor.notice, None);
        assert!(editor.cut_back(*cut, Some(text.clone())));
        assert_eq!(editor.text.text(), full);
        assert_eq!(
            editor.notice.as_ref().map(|(notice, _)| notice.as_ref()),
            Some(
                "The clipboard did not take the cut text: it is back. Too long to paste: 1 B. A \
                 note holds at most 1.0 MiB."
            )
        );
    }

    /// Ctrl+X while an input method composes over `a` of `aé` ends the composition first, so that
    /// what shows keeps no place in the text that the Cut moved, which would split `é`.
    #[test]
    fn a_cut_while_an_input_method_composes_ends_the_composition_first() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "aé");
        press(&mut editor, &["home", "shift-right"]);
        assert!(editor.mark(None, "´", None));
        let typed = press(&mut editor, &["ctrl-x"]);
        assert!(matches!(typed.as_slice(), [Typed::Cut(text, _)] if text == "a"));
        assert_eq!((editor.title.text(), editor.marked_range()), ("é", None));
        assert_eq!(editor.visible_input(), "é");
        let _ = text_input::render(editor.active(), editor.composing(), true, "");
    }

    /// X11's dead key: `´` composes over `a` of `aé`, selected, and Ctrl+X's key ends the
    /// composition, which X11 commits before that key reaches the editor. Committed with Ctrl down,
    /// it is no text: the composition ends, `a` stays selected, and Ctrl+X cuts `a`, not the
    /// accent typed over it. The same commit without the chord types the accent, as a dead key
    /// does before a key it composes nothing with; and Ctrl with Alt is AltGr, which types.
    #[test]
    fn a_dead_key_that_a_chord_ends_commits_nothing_and_the_cut_takes_the_selection() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "aé");
        press(&mut editor, &["home", "shift-right"]);
        assert!(editor.mark(None, "´", None));
        let chord = |chord| Keystroke::parse(chord).unwrap().modifiers;
        assert!(editor.commit(None, "´", chord("ctrl-x")));
        assert_eq!(
            (
                editor.title.text(),
                editor.title.selection(),
                editor.marked_range()
            ),
            ("aé", 0..1, None)
        );
        let typed = press(&mut editor, &["ctrl-x"]);
        assert!(matches!(typed.as_slice(), [Typed::Cut(text, _)] if text == "a"));
        assert_eq!(editor.title.text(), "é");

        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "aé");
        press(&mut editor, &["home", "shift-right"]);
        assert!(editor.mark(None, "´", None));
        assert!(editor.commit(None, "´", chord("q")));
        assert_eq!(editor.title.text(), "´é");
        assert!(!text_input::chorded(chord("ctrl-alt-q")));
        assert!(text_input::chorded(chord("cmd-c")));
    }

    /// Nothing committed over no range, as Windows' Japanese input method commits when it cancels
    /// a composition, deletes nothing, composing or not: the field and what it selects stay.
    /// Nothing over a range that the platform names deletes it.
    #[test]
    fn nothing_committed_over_no_range_deletes_nothing() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "Team");
        press(&mut editor, &["shift-left", "shift-left"]);
        let version = editor.draft_version;
        assert!(!editor.commit_text(None, ""));
        assert!(editor.mark(None, "か", None) && editor.unmark());
        assert!(!editor.commit_text(None, ""));
        assert_eq!(
            (editor.title.text(), editor.title.selection()),
            ("Team", 2..4)
        );
        assert_eq!(editor.draft_version, version);
        assert!(editor.commit_text(Some(2..4), ""));
        assert_eq!(editor.title.text(), "Te");
    }

    /// As the review found it: `old` selected, a paste of `P` that waits over it, Ctrl+A again,
    /// and `日` composed over what is selected. Once `P` lands, the selection holds it, and so does
    /// what the composition replaces once it commits: `日`, not `P日`. Composed over the selection
    /// that the paste was asked for over, unchosen since, it goes after `P`, as it would had `P`
    /// landed at once.
    #[test]
    fn a_composition_over_a_selection_holds_a_paste_that_lands_under_it_as_the_selection_does() {
        for (again, committed) in [(true, "日"), (false, "P日")] {
            let mut editor = NoteEditor::create([0., 0.]);
            editor.commit_text(None, "old");
            press(&mut editor, &["ctrl-a"]);
            let paste = editor.paste();
            if again {
                press(&mut editor, &["ctrl-a"]);
            }
            assert!(editor.mark(None, "日", None));
            assert!(editor.pasted(paste, Some(Pasted::new("P".into()))));
            assert_eq!(editor.title.selected(), if again { "P" } else { "" });
            assert_eq!(editor.visible_input(), if again { "日" } else { "P日" });
            assert!(editor.commit_text(None, "日"));
            assert_eq!(editor.title.text(), committed, "again: {again}");
        }
    }

    /// As the review found it: a paste that waits, then Ctrl+A and `X`, which replaces what the
    /// paste would bring, and Save. That paste can no longer change the text: Save sends `X` at
    /// once, and the clipboard, answering it with nothing, says nothing of Save. A paste that can
    /// still change the text holds a Save until it lands, and the clipboard answering the other
    /// with nothing meanwhile does not take that Save back.
    #[test]
    fn a_save_never_waits_for_a_paste_that_typing_replaced() {
        let board = scene(vec![note(3, None, "old")]);
        let mut editor = edit(&board);
        let paste = editor.paste();
        press(&mut editor, &["ctrl-a"]);
        assert!(editor.commit_text(None, "X"));
        assert!(!editor.waits(), "the paste cannot change the text");
        assert!(!editor.defer_save());
        assert!(matches!(
            editor.save(&board),
            Save::Write(EditAction::Note { markdown: Some(text), .. }) if text == "X"
        ));
        assert!(!editor.pasted(paste, None), "it waits no more");
        assert_eq!((editor.text.text(), &editor.notice), ("X", &None));

        let mut editor = edit(&board);
        let replaced = editor.paste();
        press(&mut editor, &["ctrl-a"]);
        assert!(editor.commit_text(None, "X"));
        let paste = editor.paste();
        assert!(
            editor.waits() && editor.defer_save(),
            "Save waits for `paste`"
        );
        assert!(!editor.pasted(replaced, None));
        assert!(!editor.paste_save_ready());
        assert!(editor.pasted(paste, Some(Pasted::new("Y".into()))));
        assert!(editor.paste_save_ready(), "the Save that waited goes on");
        assert!(matches!(
            editor.save(&board),
            Save::Write(EditAction::Note { markdown: Some(text), .. }) if text == "XY"
        ));
    }

    /// As the review found it, with a paste between: Ctrl+V at the end of `old`, whose answer is
    /// slow, then Ctrl+A and Ctrl+V over all of it, answered with `new`. The second replaced all
    /// that the first could bring, so the first waits no more: Save sends `new` at once, and the
    /// first's late answer lands nowhere and says nothing.
    #[test]
    fn a_save_never_waits_for_a_paste_that_a_later_paste_replaced() {
        let board = scene(vec![note(3, None, "old")]);
        let mut editor = edit(&board);
        let stalled = editor.paste();
        press(&mut editor, &["ctrl-a"]);
        let paste = editor.paste();
        assert!(editor.pasted(paste, Some(Pasted::new("new".into()))));
        assert_eq!(editor.text.text(), "new");
        assert!(!editor.waiting(Field::Text).holds(stalled));
        assert!(!editor.waits() && !editor.defer_save());
        assert!(matches!(
            editor.save(&board),
            Save::Write(EditAction::Note { markdown: Some(text), .. }) if text == "new"
        ));
        assert!(!editor.pasted(stalled, Some(Pasted::new("late".into()))));
        assert_eq!((editor.text.text(), &editor.notice), ("new", &None));
    }

    /// As the review found it (r9 #11): after `pre`, an input method composes `abc`, then names
    /// `1..2` of it for `X`, as AppKit names a range from the start of what it composes: `preaXc`
    /// shows. Where the platform names a range from the field's start, `4..5` is the same place.
    #[test]
    fn a_range_named_while_composing_counts_as_the_platform_counts_it() {
        for (relative, range) in [(true, 1..2), (false, 4..5)] {
            let mut editor = NoteEditor::create([0., 0.]);
            editor.commit_text(None, "pre");
            assert!(editor.mark_in(None, "abc", None, relative));
            assert!(editor.mark_in(Some(range), "X", None, relative));
            assert_eq!(editor.visible_input(), "preaXc", "relative: {relative}");
            assert!(editor.accept());
            assert_eq!(editor.title.text(), "preaXc");
        }
    }

    /// As the review found it (r9 #12): an input method composes `abc` at the field's start, then
    /// commits `X` over `1..2` of it: all of it commits, with `X` over that part. Nothing
    /// committed over all of what it composes still cancels it.
    #[test]
    fn a_commit_over_part_of_what_is_composed_commits_the_rest_around_it() {
        let mut editor = NoteEditor::create([0., 0.]);
        assert!(editor.mark(None, "abc", None));
        assert!(editor.commit_text(Some(1..2), "X"));
        assert_eq!(editor.title.text(), "aXc");
        assert_eq!(editor.marked_range(), None);
        assert!(editor.mark(None, "abc", None));
        assert!(editor.commit_text(Some(3..6), ""));
        assert_eq!((editor.title.text(), editor.marked_range()), ("aXc", None));
    }

    /// As the review found it (r9 #13): `p` typed, then an input method composes `かな`, and
    /// AppKit's `unmarkText` ends it without committing: what it composed stays, `pかな`.
    #[test]
    fn appkit_ending_a_composition_keeps_what_it_composed() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "p");
        assert!(editor.mark(None, "かな", None));
        assert!(editor.accept());
        assert_eq!(
            (editor.title.text(), editor.marked_range()),
            ("pかな", None)
        );
        assert!(!editor.accept(), "nothing is composed");
    }

    /// As the review found it (r9 #14): Save on a long note that must be read again first, then a
    /// paste, or a composition, before the read ends: that Save was for the draft without them,
    /// so the read does not send it.
    #[test]
    fn a_save_that_waits_for_a_read_is_not_sent_once_a_paste_or_a_composition_comes() {
        let long = "c".repeat(450);
        let board = scene(vec![note(5, None, &listed(&long))]);
        for compose in [false, true] {
            let mut editor = edit(&board);
            editor.start_read();
            editor.finish_read(FIRST, whole(5, "", &long));
            editor.commit_text(None, "!");
            editor.reread(true);
            assert!(editor.start_read().is_some());
            if compose {
                assert!(editor.mark(None, "か", None));
            } else {
                editor.paste();
            }
            assert!(
                !editor.finish_read(FIRST, whole(5, "", &long)),
                "compose: {compose}"
            );
        }
    }

    /// As the review found it (r9 #15): Save while the editor reads again a note that it holds
    /// whole, as it does after a reconnect: the Save waits for the read, and goes on once the read
    /// finds the note as it was; not once it finds that the host changed it.
    #[test]
    fn a_save_during_a_reread_goes_on_once_the_read_finds_the_note_unchanged() {
        let long = "c".repeat(450);
        let board = scene(vec![note(5, None, &listed(&long))]);
        let reopened = (FIRST.0 + 1, FIRST.1);
        for (host, goes) in [(long.clone(), true), (long.clone() + " theirs", false)] {
            let mut editor = edit(&board);
            editor.start_read();
            editor.finish_read(FIRST, whole(5, "", &long));
            editor.commit_text(None, "!");
            assert!(!editor.save_after_read(), "no read is under way");
            editor.observe_opening(reopened);
            assert!(editor.start_read().is_some());
            assert!(editor.save_after_read(), "Save waits for the read");
            assert_eq!(editor.finish_read(reopened, whole(5, "", &host)), goes);
        }
    }

    /// As the review found it (r9 #16): once a Save is on its way, a paste asked for, which the
    /// clipboard answers with nothing: the draft changed as the paste was asked for, so the
    /// verdict on the earlier Save does not close the editor.
    #[test]
    fn a_save_verdict_after_a_paste_that_brought_nothing_keeps_the_editor() {
        let board = scene(vec![note(3, None, "old")]);
        let mut editor = edit(&board);
        editor.commit_text(None, "!");
        let Save::Write(action) = editor.save(&board) else {
            panic!("a changed note writes");
        };
        editor.submit(&action);
        let paste = editor.paste();
        assert!(editor.pasted(paste, None));
        assert_eq!(editor.text.text(), "old!");
        assert!(!editor.saved(None));
    }

    /// As the review found it (r10): an empty note's text, a paste of `AB` whose answer is late,
    /// Ctrl+Enter, then Backspace, which shows nothing to erase while the paste waits. Once `AB`
    /// landed, the Save went for `A`, which no Save was pressed for. An erase while something
    /// waits changes the draft that the answer brings: the Save waits for another Ctrl+Enter. A
    /// key that only moves leaves it to go on, and so, as a review of r11 found, does Delete,
    /// which erases nothing at the end of the text, wherever the paste leaves that.
    #[test]
    fn an_erase_while_a_paste_waits_takes_back_the_save_that_waited_for_it() {
        for (key, goes, ends) in [
            ("backspace", false, "A"),
            ("left", true, "AB"),
            ("delete", true, "AB"),
        ] {
            let mut editor = NoteEditor::create([0., 0.]);
            press(&mut editor, &["tab"]);
            let paste = editor.paste();
            assert!(editor.defer_save());
            press(&mut editor, &[key]);
            assert_eq!(editor.text.text(), "", "{key}: nothing shows yet");
            assert!(editor.pasted(paste, Some(Pasted::new("AB".into()))));
            assert_eq!(
                (editor.text.text(), editor.paste_save_ready()),
                (ends, goes),
                "{key}"
            );
        }
    }

    /// As the review found it (r10, r9 #15): `ABC` open whole, `C` selected while a reconnect's
    /// read of it is under way, which finds it as it was. The read took the note up anew, which
    /// let go of the selection, so `X` went after `C`, and it dropped a Save that waited for it.
    /// A note the host holds as it was stays as it is, selection and all, and a Save that waited
    /// for the read goes on, to find nothing to write.
    #[test]
    fn a_reread_that_finds_the_note_as_it_was_keeps_the_selection_and_the_save() {
        let board = scene(vec![note(3, None, "ABC")]);
        let reopened = (FIRST.0 + 1, FIRST.1);
        for save in [false, true] {
            let mut editor = edit(&board);
            press(&mut editor, &["shift-left"]);
            editor.observe_opening(reopened);
            assert!(editor.start_read().is_some());
            if save {
                assert!(editor.save_after_read(), "Save waits for the read");
            }
            assert_eq!(editor.finish_read(reopened, whole(3, "", "ABC")), save);
            assert_eq!(editor.text.selected(), "C", "save: {save}");
            if save {
                assert_eq!(editor.save(&board), Save::Unchanged);
            } else {
                editor.commit_text(None, "X");
                assert_eq!(editor.text.text(), "ABX");
            }
        }
    }

    /// As the review found it (r10): `A|B`, a paste at the caret whose answer is late, Shift+Left,
    /// and an input method that composes `x` over a range it names, `A`, which is what is
    /// selected. Once `Y` landed, what was composed went where the selection moved to, over `Y`:
    /// `AxB`. A composition goes in place of the selection only where the platform names no range
    /// for it; over a range it names, it keeps to the bytes it names: `xYB`, as when the paste
    /// lands at once.
    #[test]
    fn a_composition_over_a_range_it_names_keeps_to_those_bytes_as_a_paste_lands() {
        for late in [false, true] {
            let mut editor = NoteEditor::create([0., 0.]);
            editor.commit_text(None, "AB");
            press(&mut editor, &["left"]);
            let paste = editor.paste();
            if !late {
                assert!(editor.pasted(paste, Some(Pasted::new("Y".into()))));
            }
            press(&mut editor, &["shift-left"]);
            assert!(editor.mark_in(Some(0..1), "x", None, false));
            if late {
                assert_eq!(editor.title.selection(), 0..1, "what it names is selected");
                assert!(editor.pasted(paste, Some(Pasted::new("Y".into()))));
            }
            assert_eq!(editor.visible_input(), "xYB", "late: {late}");
            assert!(editor.commit_text(None, "x"));
            assert_eq!(editor.title.text(), "xYB", "late: {late}");
        }
    }

    /// As a review of r11 found it: `A|B`, a paste at the caret whose answer is late, Shift+Left,
    /// and an input method that composes `x` over what is selected, `A`, then commits `X` over
    /// what it composed, which it names. Answered after the commit, the paste found the commit
    /// gone to the bytes of `A`, though the selection had moved to `Y`: `XYB`, where it gives
    /// `AXB` answered before. A commit inside what is composed over the selection goes over the
    /// selection, which it follows.
    #[test]
    fn a_commit_over_what_is_composed_over_the_selection_follows_it_as_a_paste_lands() {
        for late in [false, true] {
            let mut editor = NoteEditor::create([0., 0.]);
            editor.commit_text(None, "AB");
            press(&mut editor, &["left"]);
            let paste = editor.paste();
            if !late {
                assert!(editor.pasted(paste, Some(Pasted::new("Y".into()))));
            }
            press(&mut editor, &["shift-left"]);
            assert!(editor.mark(None, "x", None));
            let composed = editor.marked_range();
            assert!(editor.commit_text(composed, "X"));
            if late {
                assert!(editor.pasted(paste, Some(Pasted::new("Y".into()))));
            }
            assert_eq!(editor.title.text(), "AXB", "late: {late}");
        }
    }

    /// As a review of r11 found it: `abc`, two pastes at its start whose answers are late, then
    /// Home, Right, Right and Delete, which shows `ab`, and an input method that composes `X`
    /// over `b`, a range it names. Answered `P` first, the steps done with `P` alone took `b`, and
    /// what was composed lost its place, so it went beside `b` once `QQ` landed: `PQaXbc`, where
    /// the other order gives `PQaXc`. A composition keeps to the bytes it names for as long as
    /// what waits under it does, and so does what it commits: accepted between the answers, when
    /// what shows under it is not yet `b`, it gave `PQabX` (r11), and `PQ語語好` for `好` over
    /// `語語語`, where accepting it before or after both answers gives `PQaXc`, and `PQ語好語`.
    #[test]
    fn a_composition_keeps_to_the_bytes_it_names_whatever_order_the_pastes_under_it_land_in() {
        for (text, marked, ends) in [("abc", "X", "PQaXc"), ("語語語", "好", "PQ語好語")] {
            for accepted in 0..3 {
                for order in orders(2) {
                    let mut editor = NoteEditor::create([0., 0.]);
                    editor.commit_text(None, text);
                    press(&mut editor, &["home"]);
                    let pastes = [(editor.paste(), "P"), (editor.paste(), "QQ")];
                    press(&mut editor, &["home", "right", "right", "delete"]);
                    assert!(editor.mark_in(Some(1..2), marked, None, false));
                    for (answered, index) in order.iter().enumerate() {
                        if answered == accepted {
                            assert!(editor.accept());
                        }
                        let (id, text) = pastes[*index];
                        assert!(editor.pasted(id, Some(Pasted::new(text.into()))));
                    }
                    if accepted == 2 {
                        assert!(editor.accept());
                    }
                    assert_eq!(editor.title.text(), ends, "{text} {accepted} {order:?}");
                }
            }
        }
    }

    /// `abc`, two pastes at its start whose answers are late, then Home, Right, Right and Delete,
    /// which shows `ab`, and an input method that composes `X` over `b`, a range it names. Then
    /// it does each of `acts` once as many answers came as `times` says, before both, between
    /// them, or after both, each time in either order of the answers. Returns what each of those
    /// leaves of the title once both pastes landed, with its times and order.
    fn over_more_than_is_composed(
        acts: &[&dyn Fn(&mut NoteEditor)],
        times: &[&[usize]],
    ) -> Vec<(Vec<usize>, Vec<usize>, String)> {
        let mut ended = Vec::new();
        for &times in times {
            for order in orders(2) {
                let mut editor = NoteEditor::create([0., 0.]);
                editor.commit_text(None, "abc");
                press(&mut editor, &["home"]);
                let pastes = [(editor.paste(), "P"), (editor.paste(), "QQ")];
                press(&mut editor, &["home", "right", "right", "delete"]);
                assert!(editor.mark_in(Some(1..2), "X", None, false));
                let mut acted = 0;
                for answered in 0..=order.len() {
                    while acted < acts.len() && times[acted] == answered {
                        acts[acted](&mut editor);
                        acted += 1;
                    }
                    if let Some(&index) = order.get(answered) {
                        let (id, text) = pastes[index];
                        assert!(editor.pasted(id, Some(Pasted::new(text.into()))));
                    }
                }
                ended.push((times.to_vec(), order, editor.title.text().to_owned()));
            }
        }
        ended
    }

    /// What an input method that converts a phrase names in [`over_more_than_is_composed`], as
    /// Windows' and macOS' do: what it composes and the character that shows before it, in UTF-16
    /// units of [`NoteEditor::visible_input`]. That shows `aX`, but `QX` between the answers with
    /// `QQ` first: then the steps done with `QQ` alone erase `a`, and with `P` too, the second `Q`.
    fn before_composed(editor: &NoteEditor) -> Range<usize> {
        let marked = editor.marked_range().expect("X is composed");
        let named = marked.start - 1..marked.end;
        let visible = editor.visible_input();
        let shown: String = visible
            .chars()
            .skip(named.start)
            .take(named.len())
            .collect();
        assert!(["aX", "QX"].contains(&shown.as_str()), "{visible}");
        named
    }

    /// As a review of r12 found it: in [`over_more_than_is_composed`], a commit of `Z` over what
    /// is composed and the character before it ([`before_composed`]). Between the answers, `P`
    /// first, the commit had taken `c` too, `PQZ`: what was composed went to `c`, as the steps
    /// done with `P` alone erase `b`, and the commit, which named more than it, let go of the
    /// bytes it held on to, so that its ends spread over all that came between them. A commit
    /// over what is composed and more goes over the bytes that that replaces and those it names
    /// besides, those of them that are left and no others: `PQZc`. Between the answers, `QQ`
    /// first, it names the second `Q`, which the Delete erases once `P` lands: it goes over `b`
    /// alone, `PQaZc`.
    #[test]
    fn a_commit_over_more_than_is_composed_goes_over_only_the_bytes_that_it_names() {
        let commit = |editor: &mut NoteEditor| {
            let named = before_composed(editor);
            assert!(editor.commit_text(Some(named), "Z"));
        };
        for (times, order, ended) in over_more_than_is_composed(&[&commit], &[&[0], &[1], &[2]]) {
            let ends = if times == [1] && order == [1, 0] {
                "PQaZc"
            } else {
                "PQZc"
            };
            assert_eq!(ended, ends, "{times:?} {order:?}");
        }
    }

    /// As a review of r12 found it: in [`over_more_than_is_composed`], the input method composes
    /// `Z` over what it composes and the character before it ([`before_composed`]), and AppKit
    /// then ends it, keeping it. Widened over more of the field, what was composed let go of the
    /// bytes it held on to, as it does when it goes elsewhere, and spread over what came between
    /// its ends. It holds on to them, and to those it widened over: once both pastes land, `Z`
    /// is in place of `a` and `b`, `PQZc`, whenever it widened and AppKit ended it, but for where
    /// it widened over the second `Q` between the answers, `QQ` first: then in place of `b`
    /// alone, `PQaZc`.
    #[test]
    fn a_composition_widened_over_more_of_the_field_holds_on_to_the_bytes_it_held() {
        let widen = |editor: &mut NoteEditor| {
            let named = before_composed(editor);
            assert!(editor.mark_in(Some(named), "Z", None, false));
            assert_eq!(editor.composition.text(), "Z");
        };
        let accept = |editor: &mut NoteEditor| assert!(editor.accept());
        let times: [&[usize]; 6] = [&[0, 0], &[0, 1], &[0, 2], &[1, 1], &[1, 2], &[2, 2]];
        for (times, order, ended) in over_more_than_is_composed(&[&widen, &accept], &times) {
            let ends = if times[0] == 1 && order == [1, 0] {
                "PQaZc"
            } else {
                "PQZc"
            };
            assert_eq!(ended, ends, "{times:?} {order:?}");
        }
    }

    /// As a review of r12 found it: `zabq`, Home, Right, a paste whose answer is late, then Home,
    /// Right, Right and Delete, which shows `zaq`, and the platform replacing `a`, a range it
    /// names, with `β`. Once `P` landed, the replacement had taken `P` and `b` too, `zβq`: with
    /// `P` in, the keys erase `a`, and the range went from the byte before `a` to the byte after
    /// it, over all that came between. A range that the platform names goes over those of its
    /// bytes that are left, and nothing else: none is, so `β` goes where `a` was, after `z`,
    /// `zβPbq`. Nor does it go over what lands between its bytes: `ab`, with a paste between
    /// them whose answer is late, and both replaced with `β`, leaves `P`, `βP`.
    #[test]
    fn a_range_the_platform_names_goes_over_only_its_own_bytes_however_a_paste_lands() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "zabq");
        press(&mut editor, &["home", "right"]);
        let paste = editor.paste();
        press(&mut editor, &["home", "right", "right", "delete"]);
        assert_eq!(editor.title.text(), "zaq");
        assert!(editor.commit_text(Some(1..2), "β"));
        assert_eq!(editor.title.text(), "zβq");
        assert!(editor.pasted(paste, Some(Pasted::new("P".into()))));
        assert_eq!(editor.title.text(), "zβPbq");

        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "ab");
        press(&mut editor, &["left"]);
        let paste = editor.paste();
        assert!(editor.commit_text(Some(0..2), "β"));
        assert_eq!(editor.title.text(), "β");
        assert!(editor.pasted(paste, Some(Pasted::new("P".into()))));
        assert_eq!(editor.title.text(), "βP");
    }

    /// As a review of r13 found it: `ab`, Left, a paste between the letters whose answer is late,
    /// and an input method that composes `X` over `a` and `b`, a range it names. Accepted before
    /// the answer, `X` goes over `a` and `b` alone, `XP`; but accepted after it, what was composed
    /// held on to its bytes only as long as the paste waited, and went over all that lay between
    /// them, `X`. It holds on to them until it commits: `XP` either way, and `確和` of `確`
    /// committed over `仮`, composed over the text `α🪿`, with `和` landing between them.
    #[test]
    fn a_composition_holds_on_to_the_bytes_it_names_once_the_last_answer_under_it_came() {
        let board = scene(vec![]);
        for answered in [false, true] {
            let mut editor = NoteEditor::create([0., 0.]);
            editor.commit_text(None, "ab");
            press(&mut editor, &["left"]);
            let paste = editor.paste();
            assert!(editor.mark_in(Some(0..2), "X", None, false));
            if answered {
                assert!(editor.pasted(paste, Some(Pasted::new("P".into()))));
                assert_eq!(editor.title.text(), "aPb");
            }
            assert!(editor.accept());
            if !answered {
                assert!(editor.pasted(paste, Some(Pasted::new("P".into()))));
            }
            assert_eq!(editor.title.text(), "XP", "answered: {answered}");

            let mut editor = NoteEditor::create([0., 0.]);
            press(&mut editor, &["tab"]);
            editor.commit_text(None, "α🪿");
            press(&mut editor, &["left"]);
            let paste = editor.paste();
            assert!(editor.mark_in(Some(0..3), "仮", None, false));
            if answered {
                assert!(editor.pasted(paste, Some(Pasted::new("和".into()))));
                assert_eq!(editor.text.text(), "α和🪿");
            }
            assert!(editor.commit_text(None, "確"));
            if !answered {
                assert!(editor.pasted(paste, Some(Pasted::new("和".into()))));
            }
            assert!(
                matches!(
                    editor.save(&board),
                    Save::Write(EditAction::CreateNote { markdown, .. }) if markdown == "確和"
                ),
                "answered: {answered}: {:?}",
                editor.text.text()
            );
        }
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "zabq");
        press(&mut editor, &["left", "left"]);
        let paste = editor.paste();
        assert!(editor.mark_in(Some(1..3), "X", None, false));
        assert!(editor.pasted(paste, Some(Pasted::new("P".into()))));
        assert!(editor.commit_text(Some(0..2), "Y"));
        assert_eq!(editor.title.text(), "YPq");
    }

    /// As a review of r11 found it: a note full to the byte, its first byte selected, a paste of
    /// `XX` over it, Ctrl+Shift+End, which selects all of the text only if that paste has no
    /// room, another paste of `XX`, and Save while both wait. Answered first, the first paste's
    /// refusal settled that the second went over all of the text, which then made it no matter:
    /// the Save wrote `XX` over the whole note, where the other order took it back and said why.
    /// The second goes over all of the text only because the first had no room, which says so,
    /// and takes back the Save, in either order. Where the second goes over all of the text
    /// however the first comes out, as Shift+Left and Backspace after a paste at the end leave
    /// it, that the first had no room is no matter: the Save goes, `X`, in either order.
    #[test]
    fn a_paste_over_all_of_the_text_only_because_one_before_it_had_no_room_says_so() {
        let full = "x".repeat(NOTE_BYTES);
        let board = scene(vec![note(3, None, &full)]);
        for order in orders(2) {
            let mut editor = edit(&board);
            press(&mut editor, &[TEXT_START, "shift-right"]);
            let first = editor.paste();
            press(&mut editor, &[SELECT_TO_END]);
            let second = editor.paste();
            assert!(editor.defer_save());
            for index in &order {
                assert!(editor.pasted([first, second][*index], Some(Pasted::new("XX".into()))));
            }
            assert_eq!(editor.text.text(), "XX", "{order:?}");
            assert!(!editor.paste_save_ready(), "{order:?}");
            assert!(
                editor
                    .notice
                    .as_ref()
                    .is_some_and(|(notice, _)| notice.starts_with("Too long to paste: 2 B.")),
                "{order:?}: {:?}",
                editor.notice
            );
        }
        for order in orders(2) {
            let mut editor = edit(&board);
            let first = editor.paste();
            press(&mut editor, &["shift-left", "backspace", SELECT_TO_START]);
            let second = editor.paste();
            assert!(editor.defer_save());
            for index in &order {
                editor.pasted([first, second][*index], Some(Pasted::new("X".into())));
            }
            assert_eq!(editor.text.text(), "X", "{order:?}");
            assert!(editor.paste_save_ready(), "{order:?}");
            assert_eq!(editor.notice, None, "{order:?}");
        }
    }

    /// As a review of r11 found it: `abc`, a paste, then Ctrl+A and a paste of `N` over all of the
    /// text, and Save while both wait. The first brings nothing, or more than a note holds, or is
    /// a Cut of `c` that the clipboard refuses: answered first, it took back the Save, and said
    /// that the clipboard had no text, that it was too long, or that the Cut's text was back,
    /// though `N` went over it; answered second, it said nothing. It is no matter in either order:
    /// the Save goes, with `N`, and the editor says nothing.
    #[test]
    fn what_came_to_nothing_under_a_paste_over_all_of_the_text_is_no_matter_either_way() {
        let board = scene(vec![note(3, None, "abc")]);
        for kind in ["empty", "too long", "cut"] {
            for order in orders(2) {
                let mut editor = edit(&board);
                let first = if kind == "cut" {
                    press(&mut editor, &["shift-left"]);
                    let typed = press(&mut editor, &["ctrl-x"]);
                    let [Typed::Cut(_, cut)] = typed.as_slice() else {
                        panic!("Ctrl+X cuts, not {typed:?}");
                    };
                    *cut
                } else {
                    editor.paste()
                };
                press(&mut editor, &["ctrl-a"]);
                let second = editor.paste();
                assert!(editor.defer_save());
                for index in &order {
                    if *index == 1 {
                        editor.pasted(second, Some(Pasted::new("N".into())));
                        continue;
                    }
                    match kind {
                        "empty" => editor.pasted(first, None),
                        "too long" => {
                            let huge = Pasted::new("y".repeat(NOTE_BYTES + 1));
                            editor.pasted(first, Some(huge))
                        }
                        _ => editor.cut_back(first, Some("c".into())),
                    };
                }
                assert_eq!(editor.text.text(), "N", "{kind} {order:?}");
                assert!(editor.paste_save_ready(), "{kind} {order:?}");
                assert_eq!(editor.notice, None, "{kind} {order:?}");
            }
        }
    }

    /// As a review of r11 found it: `keep`, a paste at its end whose owner has stopped, Save, then
    /// Ctrl+Home, Right, Left and Backspace, at the start of the text however the paste comes
    /// out. The Backspace took back the Save, which the paste then never sent. An erase that may
    /// erase something once what waits comes out leaves it to the answers to say whether it did:
    /// this one erased nothing, so the Save goes once the paste lands, `keepP`, also of `語語`.
    /// One that does erase something still takes the Save back
    /// ([`an_erase_while_a_paste_waits_takes_back_the_save_that_waited_for_it`]).
    #[test]
    fn an_erase_that_turns_out_to_erase_nothing_leaves_the_save_that_waits_to_go() {
        for (text, pasted) in [("keep", "P"), ("語語", "好")] {
            let board = scene(vec![note(3, None, text)]);
            let mut editor = edit(&board);
            let paste = editor.paste();
            assert!(editor.defer_save());
            press(&mut editor, &[TEXT_START, "right", "left", "backspace"]);
            assert!(
                !editor.paste_save_ready(),
                "{text}: the Save waits for the paste"
            );
            assert!(editor.pasted(paste, Some(Pasted::new(pasted.into()))));
            assert_eq!(editor.text.text(), format!("{text}{pasted}"));
            assert!(editor.paste_save_ready(), "{text}");
            assert_eq!(editor.notice, None, "{text}");
        }
    }

    /// As a review of r12 found it: `abc`, Ctrl+Home, a paste of `X`, a line break and `Z` whose
    /// answer is late, Save, then Home, Left, End, Left and Backspace. On `abc`, as it showed,
    /// Backspace erased `b`, which took back the Save at once; but with the paste in, those keys
    /// leave the caret at the text's start, where Backspace erases nothing, and the Save never
    /// went. An erase that may erase something else once what waits comes out is for the answers
    /// to settle, whatever it showed erased: this one erased nothing, so the Save goes,
    /// `X\nZabc`. One that does erase something still takes the Save back: Backspace after a
    /// paste at the end, which erases the last of what it brings, and Delete after a paste at the
    /// start, which erases what follows it. A second Save sends what they left.
    #[test]
    fn an_erase_that_showed_something_erased_but_erases_nothing_leaves_the_save_to_go() {
        let board = scene(vec![note(3, None, "abc")]);
        let mut editor = edit(&board);
        press(&mut editor, &[TEXT_START]);
        let paste = editor.paste();
        assert!(editor.defer_save());
        press(&mut editor, &["home", "left", "end", "left", "backspace"]);
        assert_eq!(editor.text.text(), "ac", "`b` shows erased");
        assert!(editor.pasted(paste, Some(Pasted::new("X\nZ".into()))));
        assert_eq!(editor.text.text(), "X\nZabc");
        assert!(editor.paste_save_ready(), "the Save goes");
        assert!(matches!(
            editor.save(&board),
            Save::Write(EditAction::Note { markdown: Some(text), .. }) if text == "X\nZabc"
        ));
        for (to, key, pasted, ends) in [
            ("end", "backspace", "XY", "abcX"),
            (TEXT_START, "delete", "X", "Xbc"),
        ] {
            let mut editor = edit(&board);
            press(&mut editor, &[to]);
            let paste = editor.paste();
            assert!(editor.defer_save());
            press(&mut editor, &[key]);
            assert!(editor.pasted(paste, Some(Pasted::new(pasted.into()))));
            assert_eq!(editor.text.text(), ends, "{key}");
            assert!(!editor.paste_save_ready(), "{key}: the Save is taken back");
            assert!(!editor.defer_save(), "{key}: nothing waits");
            assert!(
                matches!(
                    editor.save(&board),
                    Save::Write(EditAction::Note { markdown: Some(text), .. }) if text == ends
                ),
                "{key}"
            );
        }
    }

    /// As a review of r12 found it: a new note titled `T`, a paste of `AB` into its empty text
    /// whose answer is late, Save, Backspace, and Save again, then Ctrl+Home, Right, Left and
    /// Backspace. Once `AB` landed, the first Backspace had erased `B`, before the second Save,
    /// and the last erased nothing; but the first took back the second Save, and only a third
    /// created the note. An erase before a Save is part of the draft that that Save is for,
    /// whatever it comes to erase: the second Save goes, `A`, with the keys after it or without.
    #[test]
    fn an_erase_before_the_last_save_is_part_of_the_draft_that_it_saves() {
        let board = scene(vec![]);
        for after in [&[TEXT_START, "right", "left", "backspace"][..], &[]] {
            let mut editor = NoteEditor::create([0., 0.]);
            editor.commit_text(None, "T");
            press(&mut editor, &["tab"]);
            let paste = editor.paste();
            assert!(editor.defer_save());
            press(&mut editor, &["backspace"]);
            assert!(editor.defer_save());
            press(&mut editor, after);
            assert!(editor.pasted(paste, Some(Pasted::new("AB".into()))));
            assert_eq!(editor.text.text(), "A", "{after:?}");
            assert!(editor.paste_save_ready(), "{after:?}: the second Save goes");
            assert!(
                matches!(
                    editor.save(&board),
                    Save::Write(EditAction::CreateNote { title, markdown, .. })
                        if title == "T" && markdown == "A"
                ),
                "{after:?}"
            );
        }
    }

    /// As a review of r13 found it: a new note titled `T`, a paste of `A` into its empty text
    /// whose answer is late, Backspace, Save, then Ctrl+A and Backspace. Once `A` landed, the
    /// first Backspace had erased it, before the Save, and the last erased nothing; but over all
    /// of the text, the last let go of the paste, and so of what it would come to erase, and took
    /// back the Save, which never went. An erase over all of the text while a Save waits is for
    /// the answers to settle too: this one erased nothing, so the Save goes, `T` with no text, as
    /// when `A` lands before it, also with Backspace pressed again, or with a paste into the
    /// title that waits, `Tt`. Of `AB`, it erased `A`, which takes the Save back. Nor does a
    /// paste answered first settle it while one before it waits: of `A`, then `B`, it erased `A`;
    /// of `A`, then nothing, it erased nothing, and the paste that brought nothing, which it
    /// makes no matter, takes back nothing either.
    #[test]
    fn an_erase_over_all_of_the_text_while_a_save_waits_is_for_the_answers_to_settle() {
        let board = scene(vec![]);
        for (pasted, goes) in [("A", true), ("AB", false)] {
            for (late, titled, erases) in [
                (true, false, 1),
                (true, false, 2),
                (true, true, 1),
                (false, true, 1),
            ] {
                let case = format!("{pasted} late: {late} titled: {titled} erases: {erases}");
                let mut editor = NoteEditor::create([0., 0.]);
                editor.commit_text(None, "T");
                let title = titled.then(|| editor.paste());
                press(&mut editor, &["tab"]);
                let paste = editor.paste();
                press(&mut editor, &["backspace"]);
                assert!(editor.defer_save());
                press(&mut editor, &["ctrl-a"]);
                if !late {
                    assert!(editor.pasted(paste, Some(Pasted::new(pasted.into()))));
                }
                for _ in 0..erases {
                    press(&mut editor, &["backspace"]);
                }
                assert!(!editor.paste_save_ready(), "{case}: the Save waits");
                if late {
                    assert!(editor.pasted(paste, Some(Pasted::new(pasted.into()))));
                }
                assert_eq!(editor.text.text(), "", "{case}");
                if let Some(title) = title {
                    assert!(editor.pasted(title, Some(Pasted::new("t".into()))));
                }
                assert_eq!(editor.paste_save_ready(), goes, "{case}");
                let title = if titled { "Tt" } else { "T" };
                assert!(
                    !goes
                        || matches!(
                            editor.save(&board),
                            Save::Write(EditAction::CreateNote { title: saved, markdown, .. })
                                if saved == title && markdown.is_empty()
                        ),
                    "{case}"
                );
            }
        }
        for (brought, goes) in [(Some("B"), false), (None, true)] {
            let mut editor = NoteEditor::create([0., 0.]);
            press(&mut editor, &["tab"]);
            let (first, second) = (editor.paste(), editor.paste());
            press(&mut editor, &["backspace"]);
            assert!(editor.defer_save());
            press(&mut editor, &["ctrl-a", "backspace"]);
            assert!(editor.pasted(second, brought.map(|text| Pasted::new(text.into()))));
            assert!(
                !editor.paste_save_ready(),
                "{brought:?}: the Save waits for `A`"
            );
            assert_eq!(
                editor.notice, None,
                "{brought:?}: the erase makes it no matter"
            );
            assert!(editor.pasted(first, Some(Pasted::new("A".into()))));
            assert_eq!(editor.text.text(), "");
            assert_eq!(editor.paste_save_ready(), goes, "{brought:?}");
            assert_eq!(editor.notice, None, "{brought:?}");
        }
    }

    /// What an erase over all of the text kept waiting while a Save waited goes once that Save is
    /// over, and its read of the clipboard stops: pressed again, the Save goes at once, with no
    /// text, and typing, which takes it back, lets go of the paste too, whose read a paste after
    /// it could otherwise share.
    #[test]
    fn what_an_erase_over_all_of_the_text_kept_waiting_goes_once_the_save_is_over() {
        let board = scene(vec![]);
        for again in [true, false] {
            let mut editor = NoteEditor::create([0., 0.]);
            editor.commit_text(None, "T");
            press(&mut editor, &["tab"]);
            let stalled = editor.paste();
            assert!(editor.defer_save());
            press(&mut editor, &["ctrl-a", "backspace"]);
            assert!(
                editor.waiting(Field::Text).holds(stalled),
                "the Save waits to hear what it erased"
            );
            if again {
                assert!(!editor.defer_save(), "the Save goes at once");
                assert!(matches!(
                    editor.save(&board),
                    Save::Write(EditAction::CreateNote { title, markdown, .. })
                        if title == "T" && markdown.is_empty()
                ));
            } else {
                press(&mut editor, &["x"]);
                assert_eq!(editor.text.text(), "x");
                assert!(!editor.paste_save_ready());
            }
            assert!(
                !editor.waiting(Field::Text).holds(stalled),
                "again: {again}"
            );
            assert!(!editor.pasted(stalled, Some(Pasted::new("OLD".into()))));
        }
    }

    /// As a review of r11 found it: Ctrl+Super+Enter saved, as Ctrl+Enter does. Save is Ctrl+Enter,
    /// or Cmd+Enter, alone, as the editor's other shortcuts are, and another chord of Enter does
    /// nothing.
    #[test]
    fn only_ctrl_enter_or_cmd_enter_alone_saves() {
        let board = scene(vec![note(3, None, "keep")]);
        let mut editor = edit(&board);
        for chord in [
            "ctrl-cmd-enter",
            "ctrl-alt-enter",
            "ctrl-shift-enter",
            "cmd-shift-enter",
        ] {
            assert_eq!(press(&mut editor, &[chord]), [Typed::Kept], "{chord}");
        }
        assert_eq!(editor.text.text(), "keep");
        for chord in ["ctrl-enter", "cmd-enter"] {
            assert_eq!(press(&mut editor, &[chord]), [Typed::Save], "{chord}");
        }
    }

    /// As the review found it (r10): a note full to the byte, two pastes of a byte each, the
    /// first over two bytes, and Save while both wait. The second, answered first, showed no room
    /// while the first waited, and its refusal took back the Save, though both fit once both
    /// land. Only what had no room once nothing before it waits says so, and takes back a Save:
    /// as `!`, typed after a paste over the last byte, does once that paste lands.
    #[test]
    fn a_save_waits_out_whether_what_waits_has_room_until_the_answers_before_it_settle() {
        let full = "x".repeat(NOTE_BYTES);
        let board = scene(vec![note(3, None, &full)]);
        for order in orders(2) {
            let mut editor = edit(&board);
            press(&mut editor, &["home", "shift-right", "shift-right"]);
            let first = editor.paste();
            press(&mut editor, &["end"]);
            let second = editor.paste();
            assert!(editor.defer_save());
            let pastes = [(first, "P"), (second, "Q")];
            for index in &order {
                let (id, text) = pastes[*index];
                assert!(editor.pasted(id, Some(Pasted::new(text.into()))));
                assert_eq!(editor.notice, None, "{order:?}");
            }
            assert!(editor.paste_save_ready(), "{order:?}");
            let text = editor.text.text();
            assert!(text.starts_with("Px") && text.ends_with("xQ") && text.len() == NOTE_BYTES);
        }
        // As a review of r11 found it: a paste at the end, Ctrl+A, and a paste over all of the
        // text, both of `X`, and Save while both wait. Answered first, the paste at the end, which
        // has no room, took back the Save, though the paste over all of the text went over it:
        // the Save goes, with `X`, in either order.
        for order in orders(2) {
            let mut editor = edit(&board);
            press(&mut editor, &["end"]);
            let first = editor.paste();
            press(&mut editor, &["ctrl-a"]);
            let last = editor.paste();
            assert!(editor.defer_save());
            for index in &order {
                editor.pasted([first, last][*index], Some(Pasted::new("X".into())));
            }
            assert_eq!(editor.notice, None, "{order:?}");
            assert!(editor.paste_save_ready(), "{order:?}");
            assert_eq!(editor.text.text(), "X", "{order:?}");
        }
        let mut editor = edit(&board);
        press(&mut editor, &["shift-left"]);
        let paste = editor.paste();
        editor.commit_text(None, "!");
        assert_eq!(
            editor.notice, None,
            "whether `!` has room is for the paste to settle"
        );
        assert!(editor.defer_save());
        assert!(editor.pasted(paste, Some(Pasted::new("P".into()))));
        assert!(editor.text.text().ends_with("xP"));
        assert!(!editor.paste_save_ready());
        assert!(
            editor
                .notice
                .as_ref()
                .is_some_and(|(notice, _)| notice.starts_with("The note is full"))
        );
    }

    /// What a run of the fuzz below does next.
    #[derive(Clone, Copy, Debug)]
    enum Act {
        Chord(&'static str),
        Type(&'static str),
        /// An input method composes this, over what it composed, or what is selected.
        Mark(&'static str),
        /// It composes this over the first character of what it composes, as AppKit names it.
        MarkFirst(&'static str),
        /// It commits what it composes; AppKit ends it, keeping it; it cancels it.
        Commit,
        Accept,
        Cancel,
        /// Ctrl+V, and what the clipboard answers.
        Paste(Option<&'static str>),
        /// Ctrl+X, and whether the clipboard takes the text.
        Cut(bool),
        Save,
    }

    /// What the clipboard answers for a paste or a Cut.
    #[derive(Clone, Debug)]
    enum Answer {
        Paste(u64, Option<&'static str>),
        Cut(u64, Option<String>),
    }

    /// What a run leaves: both fields, what is composed where, whether a Save that waited went,
    /// and what the editor says.
    #[derive(Debug, PartialEq, Eq)]
    struct Ended {
        title: String,
        text: String,
        composed: String,
        at: Range<usize>,
        saved: bool,
        notice: Option<String>,
    }

    /// Every order of `0..count`.
    fn orders(count: usize) -> Vec<Vec<usize>> {
        if count == 0 {
            return vec![Vec::new()];
        }
        let mut all = Vec::new();
        for order in orders(count - 1) {
            for at in 0..=order.len() {
                let mut order = order.clone();
                order.insert(at, count - 1);
                all.push(order);
            }
        }
        all
    }

    /// Plays `acts` in a note of `text`: the clipboard answers the paste or Cut of act `index`
    /// right after act `due[index]` (all acts for `acts.len()`), those due together in the order
    /// of `rank`. Checks as it goes that a Save that waited is sent only if no later key changed
    /// the draft, once nothing waits, and that it is sent then if besides no answer came to
    /// nothing, and no erase since may have erased something once what waited came out, which
    /// the answers settle, whatever it showed. A Save pressed again is for the draft as it is then.
    fn play(text: &str, acts: &[Act], due: &[usize], rank: &[usize]) -> Ended {
        let board = scene(vec![note(3, Some("T"), text)]);
        let mut editor = edit(&board);
        let mut asked: Vec<(usize, Answer)> = Vec::new();
        // A Save waits; a key since changed the draft; an erase since may have; an answer since
        // came to nothing; a Save went.
        let (mut saving, mut dirty, mut maybe, mut failed, mut saved) =
            (false, false, false, false, false);
        let draft = |editor: &NoteEditor| {
            (
                editor.title.text().to_owned(),
                editor.text.text().to_owned(),
                editor.composition.text().to_owned(),
            )
        };
        for (index, act) in acts.iter().enumerate() {
            let before = draft(&editor);
            let mut asks = false;
            // A key that ends a composition is for another draft than the one a Save that waits
            // was pressed for, whatever shows; an erase that the answers settle need not be,
            // whatever it shows erased.
            let (mut keyed, mut watched) = (false, false);
            match *act {
                Act::Chord(chord) => {
                    let waiting = editor.waiting(editor.field);
                    if let Some(Key::Edit(edit)) = editor.active().key(&stroke(chord)) {
                        keyed = !editor.composition.is_empty();
                        watched =
                            saving && matches!(edit, Edit::Erase(to) if waiting.may_erase(to));
                        maybe |= watched;
                    }
                    press(&mut editor, &[chord]);
                }
                Act::Type(text) => {
                    editor.commit_text(None, text);
                }
                Act::Mark(text) => {
                    editor.mark(None, text, None);
                }
                Act::MarkFirst(text) => {
                    if editor.marked_range().is_some() {
                        editor.mark_in(Some(0..1), text, None, true);
                    }
                }
                Act::Commit => {
                    let composed = editor.composition.text().to_owned();
                    editor.commit_text(None, &composed);
                }
                Act::Accept => {
                    editor.accept();
                }
                Act::Cancel => {
                    editor.unmark();
                }
                Act::Paste(answer) => {
                    asks = true;
                    asked.push((index, Answer::Paste(editor.paste(), answer)));
                }
                Act::Cut(taken) => {
                    if let [Typed::Cut(text, id)] = press(&mut editor, &["ctrl-x"]).as_slice() {
                        asks = true;
                        let back = (!taken).then(|| text.clone());
                        asked.push((index, Answer::Cut(*id, back)));
                    }
                }
                Act::Save => {
                    if editor.defer_save() {
                        (saving, dirty, maybe, failed) = (true, false, false, false);
                    }
                }
            }
            let after = draft(&editor);
            // Ending a composition without committing it leaves the draft as Save would send it.
            let changed = (before.0, before.1) != (after.0, after.1)
                || (after.2 != before.2 && !after.2.is_empty());
            if saving && !matches!(act, Act::Save) {
                dirty |= asks || keyed || (changed && !watched);
            }
            for after in [index, acts.len()] {
                if after == acts.len() && index + 1 != acts.len() {
                    continue;
                }
                let mut now: Vec<_> = asked
                    .iter()
                    .filter(|(asked, _)| due[*asked].min(acts.len()) == after)
                    .cloned()
                    .collect();
                now.sort_by_key(|(asked, _)| rank[*asked]);
                for (_, answer) in now {
                    match answer {
                        Answer::Paste(id, text) => {
                            failed |= text.is_none();
                            editor.pasted(id, text.map(|text| Pasted::new(text.into())));
                        }
                        Answer::Cut(id, back) => {
                            failed |= back.is_some();
                            editor.cut_back(id, back);
                        }
                    }
                    if editor.paste_save_ready() {
                        assert!(
                            saving && !dirty,
                            "a Save went for a draft that changed: {acts:?} {due:?} {rank:?}"
                        );
                        // The viewer sends it, as it does once the Save is ready.
                        editor.pending_save = false;
                        (saving, saved) = (false, true);
                    }
                }
            }
        }
        assert!(!editor.waiting_any(), "{acts:?} {due:?} {rank:?}");
        assert!(
            !(saving && !dirty && !maybe && !failed),
            "a Save that waited never went: {acts:?} {due:?} {rank:?}"
        );
        Ended {
            title: editor.title.text().to_owned(),
            text: editor.text.text().to_owned(),
            composed: editor.composition.text().to_owned(),
            at: editor.composition.at(),
            saved,
            notice: editor.notice.map(|(notice, _)| notice.to_string()),
        }
    }

    /// Hundreds of random runs of keys in a note's title and text, typing, an input method
    /// composing over what it composes, committing, ending and cancelling, pastes, Cuts and
    /// Saves, the same every run, with the clipboard answering in every order once all the keys
    /// are in, and at random times between them. Answered after the keys, in any order, a run
    /// ends the same, composition included; nothing waits once all are answered; and a Save that
    /// waited goes only for the draft it was pressed for, once nothing waits ([`play`]).
    #[test]
    fn every_order_the_clipboard_answers_in_ends_alike_and_saves_only_what_was_saved() {
        const TEXTS: [&str; 4] = ["", "ab", "a\r\nb", "é x"];
        const CHORDS: [&str; 10] = [
            "left",
            "right",
            "shift-left",
            "shift-right",
            "home",
            "ctrl-a",
            "backspace",
            "delete",
            "tab",
            "enter",
        ];
        const TYPED: [&str; 4] = ["a", "é", " ", "xy"];
        const MARKED: [&str; 3] = ["か", "かな", "日本"];
        const PASTED: [Option<&str>; 4] = [Some("P"), Some("Q\nR"), Some("S\r\nT"), None];
        let mut seed = 0x0dd_ba11_c0ff_ee42_u64;
        let mut below = |count: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % count as u64) as usize
        };
        let mut compared = 0;
        for _ in 0..240 {
            let text = TEXTS[below(TEXTS.len())];
            let acts: Vec<Act> = (0..2 + below(9))
                .map(|_| match below(14) {
                    0..=2 => Act::Chord(CHORDS[below(CHORDS.len())]),
                    3 => Act::Type(TYPED[below(TYPED.len())]),
                    4 => Act::Mark(MARKED[below(MARKED.len())]),
                    5 => Act::MarkFirst(MARKED[below(MARKED.len())]),
                    6 => [Act::Commit, Act::Accept, Act::Cancel][below(3)],
                    7..=9 => Act::Paste(PASTED[below(PASTED.len())]),
                    10 | 11 => Act::Cut(below(2) == 0),
                    _ => Act::Save,
                })
                .collect();
            let count = acts.len();
            let asks: Vec<usize> = (0..count)
                .filter(|&index| matches!(acts[index], Act::Paste(_) | Act::Cut(_)))
                .collect();
            let late = vec![count; count];
            let mut ended: Option<Ended> = None;
            let all = orders(asks.len());
            for order in all.iter().step_by(all.len().div_ceil(24)) {
                let mut rank = vec![0; count];
                for (place, &ask) in order.iter().enumerate() {
                    rank[asks[ask]] = place;
                }
                let now = play(text, &acts, &late, &rank);
                match &ended {
                    Some(ended) => {
                        compared += 1;
                        assert_eq!(&now, ended, "{text:?} {acts:?} {order:?}");
                    }
                    None => ended = Some(now),
                }
            }
            for _ in 0..6 {
                let due: Vec<usize> = (0..count)
                    .map(|index| index + below(count - index + 1))
                    .collect();
                let rank: Vec<usize> = (0..count).map(|_| below(count)).collect();
                play(text, &acts, &due, &rank);
            }
        }
        assert!(compared >= 200, "{compared} orders compared");
    }
}
