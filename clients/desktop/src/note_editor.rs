//! The note editor: a new note's title and text, or a note's own, typed in a dialog over the board.
//! It writes nothing until Save, which sends one undoable step, and Esc leaves it without writing.
//! The host lists only the start of a long note, so the editor reads such a note whole first, with
//! `object.get`, and again once the host changes it, before Save goes over it.

use super::canvas_edit::Finished;
use super::{Availability, Viewer, center, editable, heading, modal, note_tail};
use crate::answering::{NOTE_BYTES, Pasted, View, byte_size};
use crate::clipboard;
use crate::palette::{ERROR, FOCUS_RING, HAIRLINE, INK, MUTED, RAISED, STALE, TILE};
use easl_desktop::{
    BoardObject, EditAction, EditOutcome, Frame, Kind, NoteText, Scene, TransportError,
};
use gpui::{
    Bounds, ClipboardItem, Context, CursorStyle, Div, ElementInputHandler, EntityInputHandler,
    Keystroke, MouseButton, MouseDownEvent, Pixels, Point, SharedString, UTF16Selection, Window,
    canvas, div, prelude::*, px, rgb,
};
use std::borrow::Cow;
use std::ops::Range;

/// A new note's size, in board units.
const NEW_NOTE: [f64; 2] = [280., 160.];
const GONE: &str = "This note is gone from the host. Esc discards your text.";
const CHANGED: &str = "The note changed on the host. Save again to replace it with your text.";
/// A long note that changed on the host: the editor reads it whole again.
const REREAD: &str = "The note changed on the host: reading it again.";

/// Ctrl+N, or Cmd+N on macOS, as the Mac app's New Note: `n` alone selects the next open ask.
pub(super) fn opens(stroke: &Keystroke) -> bool {
    command(stroke, "n")
}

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

/// A read of the whole note, with `object.get`: wanted, until the viewer starts it, then on its way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    Idle,
    Wanted,
    Reading(View),
}

/// A paste that waits for the clipboard. Its text goes where its field ended when it was asked
/// for, before what was typed since.
#[derive(Debug, PartialEq, Eq)]
struct Paste {
    id: u64,
    field: Field,
    at: usize,
}

/// The note as the editor last took it from the board: what Save writes over.
#[derive(Debug, PartialEq, Eq)]
struct Base {
    id: String,
    view: View,
    rev: u64,
    title: String,
    text: String,
}

impl Base {
    fn of(note: &BoardObject, view: View) -> Self {
        Self {
            id: note.id.clone(),
            view,
            rev: note.rev,
            title: note.own_title().unwrap_or_default().to_owned(),
            text: note.preview().unwrap_or_default().to_owned(),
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
}

pub(super) struct NoteEditor {
    /// None for a new note.
    base: Option<Base>,
    /// The note's title and text as the editor opened it: Save writes only what the user changed
    /// of them, so a host edit to the other one stays.
    opened: (String, String),
    /// Where a new note goes.
    frame: Frame,
    title: String,
    text: String,
    draft_version: u64,
    marked: String,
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
    /// The pastes that wait for the clipboard, in the order they were asked for.
    pastes: Vec<Paste>,
    pending_save: bool,
    /// The last paste's ID.
    pasted: u64,
}

impl NoteEditor {
    fn new(base: Option<Base>, frame: Frame) -> Self {
        let (title, text) = base
            .as_ref()
            .map(|base| (base.title.clone(), base.text.clone()))
            .unwrap_or_default();
        Self {
            view: base.as_ref().map_or((0, 0), |base| base.view),
            field: if base.is_some() {
                Field::Text
            } else {
                Field::Title
            },
            opened: (title.clone(), text.clone()),
            title,
            text,
            base,
            frame,
            draft_version: 0,
            marked: String::new(),
            notice: None,
            sent: None,
            session: 0,
            whole: true,
            read: Read::Idle,
            resave: false,
            pastes: Vec::new(),
            pending_save: false,
            pasted: 0,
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
        Self::new(None, frame)
    }

    /// `note`'s editor. One that the host lists only the start of is read whole first.
    fn edit(note: &BoardObject, view: View) -> Self {
        let mut base = Base::of(note, view);
        let whole = !note.listed_start();
        if !whole {
            base.text.clear();
        }
        Self {
            whole,
            read: if whole { Read::Idle } else { Read::Wanted },
            ..Self::new(Some(base), note.frame)
        }
    }

    /// Types `stroke`, unless a Save is on its way: Esc still leaves, which lets the Save go on.
    fn key(&mut self, stroke: &Keystroke, held: bool, saving: bool) -> Typed {
        let m = stroke.modifiers;
        let chord = m.control || m.platform;
        let key = stroke.key.as_str();
        match key {
            "escape" if !chord => return Typed::Cancel,
            "enter" if chord && !m.alt => return Typed::Save,
            "v" if chord && !m.alt && !m.function && !saving && self.whole => return Typed::Paste,
            _ if saving || chord || !self.whole => return Typed::Kept,
            "tab" if held => return Typed::Kept,
            "tab" => {
                self.select(match self.field {
                    Field::Title => Field::Text,
                    Field::Text => Field::Title,
                });
                return Typed::Changed;
            }
            "enter" if self.field == Field::Title => {
                self.select(Field::Text);
                return Typed::Changed;
            }
            _ => {}
        }
        match key {
            "enter" => {
                self.marked.clear();
                let end = self.active().len();
                self.replace(end..end, "\n");
            }
            "backspace" => {
                if !self.marked.is_empty() {
                    self.marked.clear();
                    self.pending_save = false;
                    return Typed::Changed;
                }
                let text = self.active();
                let Some((start, _)) = text.char_indices().next_back() else {
                    return Typed::Kept;
                };
                self.replace(start..text.len(), "");
            }
            // GPUI delivers both ordinary text and IME commits to the input handler.
            _ => return Typed::Input,
        }
        Typed::Changed
    }

    fn select(&mut self, field: Field) {
        if self.field != field {
            self.marked.clear();
            self.field = field;
        }
    }

    fn field_mut(&mut self, field: Field) -> &mut String {
        match field {
            Field::Title => &mut self.title,
            Field::Text => &mut self.text,
        }
    }

    fn active(&self) -> &str {
        match self.field {
            Field::Title => &self.title,
            Field::Text => &self.text,
        }
    }

    fn replace(&mut self, range: Range<usize>, text: &str) {
        self.field_mut(self.field)
            .replace_range(range.clone(), text);
        for paste in self
            .pastes
            .iter_mut()
            .filter(|paste| paste.field == self.field)
        {
            if paste.at > range.start {
                paste.at = if paste.at < range.end {
                    range.start
                } else {
                    paste.at - range.len() + text.len()
                };
            }
        }
        self.pending_save = false;
        self.resave = false;
        self.draft_version += 1;
    }

    fn visible_input(&self) -> Cow<'_, str> {
        if self.marked.is_empty() {
            Cow::Borrowed(self.active())
        } else {
            Cow::Owned(self.active().to_owned() + &self.marked)
        }
    }

    fn commit_text(&mut self, range: Option<Range<usize>>, text: &str) -> bool {
        let was_marked = !self.marked.is_empty();
        self.marked.clear();
        if text.chars().any(char::is_control) {
            return was_marked;
        }
        let field = self.active();
        let range = range.map_or(field.len()..field.len(), |range| utf16_bytes(field, range));
        if field[range.clone()] == *text {
            return was_marked;
        }
        self.replace(range, text);
        true
    }

    /// Why the draft cannot go over its note as `scene` shows it, if it cannot: the note left, or
    /// it changed since the editor took it, which the editor takes up now, so that the next Save
    /// replaces it, or reads again first if the host lists only its start.
    fn stale(&mut self, scene: &Scene) -> Option<&'static str> {
        let base = self.base.as_ref()?;
        let Some(note) = scene
            .object(&base.id)
            .filter(|object| object.kind == Kind::Note)
        else {
            return Some(GONE);
        };
        if base.view != self.view {
            return Some(REREAD);
        }
        // Its revision alone says whether it changed since the editor read it whole. A snapshot
        // older than that read shows an older one.
        if note.listed_start() {
            return (note.rev > base.rev).then_some(REREAD);
        }
        self.adopt(Base::of(note, self.view))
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
            self.read = Read::Wanted;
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
            self.title.clone_from(&now.title);
            self.text.clone_from(&now.text);
            self.base = Some(now);
            return false;
        }
        if self.base.as_ref().is_some_and(|base| base.view != view) {
            // Untouched fields follow the restored note; fields with user work stay in the draft.
            let untouched = |field| {
                (self.marked.is_empty() || self.field != field)
                    && !self.pastes.iter().any(|paste| paste.field == field)
            };
            let title = self.title == self.opened.0 && untouched(Field::Title);
            let text = self.text == self.opened.1 && untouched(Field::Text);
            if title {
                self.opened.0.clone_from(&now.title);
                self.title.clone_from(&now.title);
            }
            if text {
                self.opened.1.clone_from(&now.text);
                self.text.clone_from(&now.text);
            }
            if title && text {
                self.base = Some(now);
                return false;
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

    /// Ctrl+V: a paste where the keys type now, which waits for the clipboard. Returns its ID.
    fn paste(&mut self) -> u64 {
        self.pending_save = false;
        self.pasted += 1;
        self.pastes.push(Paste {
            id: self.pasted,
            field: self.field,
            at: self.active().len(),
        });
        self.pasted
    }

    /// The clipboard answered paste `id` with `pasted`, or with nothing. Its text goes where it was
    /// asked for, as one change of the draft, unless it would take its field past what a note
    /// holds. Returns whether what shows changed.
    fn pasted(&mut self, id: u64, pasted: Option<Pasted>) -> bool {
        let Some(index) = self.pastes.iter().position(|paste| paste.id == id) else {
            return false;
        };
        let paste = self.pastes.remove(index);
        let Some(pasted) = pasted.filter(|pasted| pasted.len() != 0) else {
            if std::mem::take(&mut self.pending_save) {
                self.notice = Some(("No clipboard text. Save was not sent.".into(), STALE));
            }
            return true;
        };
        let length = pasted.len();
        let field = self.field_mut(paste.field);
        if field.len() + length > NOTE_BYTES {
            self.pending_save = false;
            self.notice = Some((
                format!(
                    "Too long to paste: {}. A note holds at most {}.",
                    pasted.size(),
                    byte_size(NOTE_BYTES)
                )
                .into(),
                STALE,
            ));
            return true;
        }
        field.insert_str(paste.at, &pasted.into_text());
        // The pastes asked for after it, at or after it in its field, go after its text.
        for later in &mut self.pastes[index..] {
            if later.field == paste.field && later.at >= paste.at {
                later.at += length;
            }
        }
        self.draft_version += 1;
        true
    }

    /// Save waits: for the note's read, or for the clipboard.
    fn waits(&self) -> bool {
        self.read != Read::Idle || !self.pastes.is_empty()
    }

    fn defer_save(&mut self) -> bool {
        if self.pastes.is_empty() {
            return false;
        }
        self.pending_save = true;
        true
    }

    fn paste_save_ready(&self) -> bool {
        self.pending_save && self.sent.is_none() && !self.waits()
    }

    /// Save found no board that can take an edit, which the editor says: it sends nothing, and a
    /// Save that waited for a paste is over, so that once the board is back the editor neither says
    /// that it saves nor saves unasked.
    fn unsent(&mut self) {
        self.pending_save = false;
    }

    fn save(&mut self, scene: &Scene) -> Save {
        let title = self.title != self.opened.0;
        let text = self.text != self.opened.1;
        if self.base.is_some() && !title && !text {
            return Save::Unchanged;
        }
        let stale = self.stale(scene);
        if let Some(problem @ (GONE | REREAD)) = stale {
            return Save::Stale(problem);
        }
        let Some(base) = &self.base else {
            return Save::Write(EditAction::CreateNote {
                frame: self.frame,
                title: self.title.clone(),
                markdown: self.text.clone(),
            });
        };
        let title = title && self.title != base.title;
        let text = text && self.text != base.text;
        if !title && !text {
            return Save::Unchanged;
        }
        if let Some(problem) = stale {
            return Save::Stale(problem);
        }
        Save::Write(EditAction::Note {
            id: base.id.clone(),
            rev: base.rev,
            title: title.then(|| self.title.clone()),
            markdown: text.then(|| self.text.clone()),
        })
    }

    fn submit(&mut self, action: &EditAction) {
        let (title, text) = match action {
            EditAction::CreateNote {
                title, markdown, ..
            } => (Some(title.clone()), Some(markdown.clone())),
            EditAction::Note {
                title, markdown, ..
            } => (title.clone(), markdown.clone()),
            _ => unreachable!("only the editor's writes are submitted here"),
        };
        self.sent = Some(Submitted {
            view: self.view,
            draft_version: self.draft_version,
            title,
            text,
        });
    }

    pub(super) fn forget_save(&mut self) {
        self.sent = None;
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
            && self.marked.is_empty()
            && self.pastes.is_empty()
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
        } else if !self.pastes.is_empty() {
            ("Pasting…".into(), MUTED)
        } else if let Some(notice) = &self.notice {
            notice.clone()
        } else if cfg!(target_os = "macos") {
            ("Tab: Title or text   ·   ⌘↩: Save".into(), MUTED)
        } else {
            ("Tab: Title or text   ·   Ctrl+Enter: Save".into(), MUTED)
        }
    }
}

fn utf16_bytes(text: &str, range: Range<usize>) -> Range<usize> {
    let boundary = |offset| {
        let mut units = 0;
        for (byte, c) in text.char_indices() {
            if units >= offset {
                return byte;
            }
            units += c.len_utf16();
        }
        text.len()
    };
    boundary(range.start)..boundary(range.end.max(range.start))
}

impl Viewer {
    fn input_text(&self) -> Option<Cow<'_, str>> {
        if let Some(editor) = &self.editor {
            Some(editor.visible_input())
        } else if let Some(switcher) = &self.switcher {
            Some(Cow::Borrowed(switcher.filter()))
        } else if let Some(find) = &self.find {
            Some(Cow::Borrowed(find.query()))
        } else if self.inspector.is_none() {
            self.answering.typing_note().map(Cow::Borrowed)
        } else {
            None
        }
    }
}

impl EntityInputHandler for Viewer {
    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        if let Some(editor) = &self.editor {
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
        let end = if let Some(editor) = &self.editor {
            editor.active().encode_utf16().count() + editor.marked.encode_utf16().count()
        } else {
            self.input_text()?.encode_utf16().count()
        };
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let editor = self
            .editor
            .as_ref()
            .filter(|editor| !editor.marked.is_empty())?;
        let start = editor.active().encode_utf16().count();
        Some(start..start + editor.marked.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.editor
            && !editor.marked.is_empty()
        {
            editor.marked.clear();
            cx.notify();
        }
    }

    fn paste(&mut self, _: ClipboardItem, _: &mut Window, _: &mut Context<Self>) {}

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = if let Some(editor) = &mut self.editor {
            !self.edits.saving() && editor.whole && editor.commit_text(range, text)
        } else if self.switcher.is_some() {
            self.switcher_text(text)
        } else if self.find.is_some() {
            self.find_text(text)
        } else if self.inspector.is_none() && self.answering.commit_text(text) {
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
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.edits.saving()
            && let Some(editor) = self.editor.as_mut().filter(|editor| editor.whole)
            && editor.marked != text
        {
            editor.marked.clear();
            editor.marked.push_str(text);
            editor.pending_save = false;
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

pub(super) fn text_input(cx: &Context<Viewer>) -> impl IntoElement {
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

/// A field: the end of its text, where typing goes, with a caret while it has the keys.
fn text_box(editor: &NoteEditor, field: Field, cx: &Context<Viewer>) -> Div {
    let (text, placeholder) = match field {
        Field::Title => (&editor.title, "Title"),
        Field::Text => (&editor.text, "Text"),
    };
    let focused = editor.field == field;
    let caret = if focused { "\u{258f}" } else { "" };
    let marked = if focused { editor.marked.as_str() } else { "" };
    let (tail, cut) = note_tail(text);
    div()
        .px_2()
        .py_1()
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(if focused { FOCUS_RING } else { HAIRLINE }))
        .bg(rgb(TILE))
        .text_size(px(13.))
        .whitespace_normal()
        .cursor(CursorStyle::IBeam)
        .children(cut.then(|| {
            div()
                .text_color(rgb(MUTED))
                .child(format!("… ({})", byte_size(text.len())))
        }))
        .child(if text.is_empty() && marked.is_empty() {
            div()
                .text_color(rgb(MUTED))
                .child(format!("{caret}{placeholder}"))
        } else {
            div()
                .text_color(rgb(INK))
                .child(format!("{tail}{marked}{caret}"))
        })
        .when(focused, |field| field.relative().child(text_input(cx)))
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
    /// Ctrl+N: the editor for a new note in the middle of the view.
    pub(super) fn new_note(&mut self, window: &Window) {
        if self.edit_scene().is_none() {
            self.edits.notice = Some("Board editing is unavailable.".into());
        } else if !self.edits.busy() {
            let middle = self.camera.world(center(self.viewport(window)));
            self.open_editor(NoteEditor::create(middle));
        }
    }

    /// `e`: the editor for the selected note. The host lists only the start of a long note, which
    /// the editor reads whole before anything is typed into it.
    pub(super) fn edit_note(&mut self) {
        let Some(scene) = self.edit_scene() else {
            self.edits.notice = Some("Board editing is unavailable.".into());
            return;
        };
        let Some(object) = self.selection.single().and_then(|id| scene.object(id)) else {
            return;
        };
        let editor = match object.kind {
            Kind::Note => Ok(NoteEditor::edit(object, (self.link, scene.epoch))),
            _ => Err("Only notes can be edited here."),
        };
        match editor {
            Ok(_) if self.edits.busy() => {}
            Ok(editor) => self.open_editor(editor),
            Err(problem) => self.edits.notice = Some(problem.into()),
        }
    }

    fn open_editor(&mut self, mut editor: NoteEditor) {
        editor.session = self.answering.stretch();
        self.editor = Some(editor);
        self.answering.release();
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
        let pasted = clipboard::text(cx, session);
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
        let typed = editor.key(stroke, held, saving);
        if typed == Typed::Input {
            return;
        }
        cx.stop_propagation();
        match typed {
            Typed::Input => unreachable!(),
            Typed::Changed => window.notify_text_input_changed(&self.keyboard),
            Typed::Kept => return,
            Typed::Paste => self.paste_note(cx),
            Typed::Save if held => return,
            Typed::Save => self.save_note(),
            Typed::Cancel if held => return,
            Typed::Cancel => self.close_editor(),
        }
        cx.notify();
    }

    /// Closes the editor, and stops a read of the clipboard for its pastes. A key still held down
    /// from typing into it does nothing more until it comes up, though the editor closed without a
    /// key, so that it never acts on the board.
    pub(super) fn close_editor(&mut self) {
        if let Some(editor) = self.editor.take()
            && !editor.pastes.is_empty()
        {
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
        if self.edits.busy() || editor.sent.is_some() || editor.read != Read::Idle {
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
                editor.marked.clear();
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
            Finished::Grouped(id) => self.selection.select(&id),
            Finished::Ungrouped(members) => {
                self.selection = members;
                if let Some(scene) = &self.scene {
                    self.selection.install(scene);
                }
            }
            Finished::Edit => {}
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
        let Some(finished) = self
            .editor
            .as_ref()
            .and_then(|editor| editor.late_verdict(epoch, result))
        else {
            return false;
        };
        if let Finished::Saved(created) = &finished {
            self.edits.notice = Some(match created {
                Some(_) => "Note created.".into(),
                None => "Note saved.".into(),
            });
        }
        self.finish_edit(finished);
        true
    }

    pub(super) fn note_editor(&self, cx: &Context<Self>) -> Option<Div> {
        let editor = self.editor.as_ref()?;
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
        let panel = div()
            .max_w(px(560.))
            .child(heading(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(if editor.base.is_some() {
                        "Edit note"
                    } else {
                        "New note"
                    }),
                "Esc to cancel",
            ))
            .child(
                text_box(editor, Field::Title, cx)
                    .on_mouse_down(MouseButton::Left, field(Field::Title)),
            )
            .child(
                text_box(editor, Field::Text, cx)
                    .min_h(px(128.))
                    .on_mouse_down(MouseButton::Left, field(Field::Text)),
            )
            .child(
                div()
                    .flex_none()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(rgb(color))
                    .child(status),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .gap_2()
                    .text_size(px(12.))
                    .child(
                        button(
                            "Save",
                            if cfg!(target_os = "macos") {
                                "⌘↩"
                            } else {
                                "Ctrl+Enter"
                            },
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
    use serde_json::{Value, json};

    const FIRST: View = (1, 7);

    fn edit(board: &Scene) -> NoteEditor {
        NoteEditor::edit(board.object("obj_note").unwrap(), FIRST)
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

    #[test]
    fn only_ctrl_n_and_cmd_n_open_a_new_note() {
        for chord in ["ctrl-n", "cmd-n"] {
            assert!(opens(&stroke(chord)), "{chord}");
        }
        for chord in [
            "n",
            "shift-n",
            "ctrl-shift-n",
            "ctrl-alt-n",
            "ctrl-cmd-n",
            "ctrl-m",
        ] {
            assert!(!opens(&stroke(chord)), "{chord}");
        }
    }

    #[test]
    fn every_board_shortcut_types_or_stays_in_the_editor() {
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
        assert_eq!(editor.title, "neqbr14h ");
        assert_eq!(editor.text, "q\nx");
        assert_eq!(press(&mut editor, &["tab", "backspace"])[1], Typed::Changed);
        assert_eq!(editor.title, "neqbr14h");
        assert_eq!(press(&mut editor, &["ctrl-enter"]), [Typed::Save]);
        assert_eq!(press(&mut editor, &["cmd-enter"]), [Typed::Save]);
        assert_eq!(press(&mut editor, &["escape"]), [Typed::Cancel]);
        assert_eq!(editor.key(&stroke("y"), false, true), Typed::Kept);
        assert_eq!(editor.key(&stroke("escape"), false, true), Typed::Cancel);
        assert_eq!(editor.key(&stroke("tab"), true, false), Typed::Kept);
        assert_eq!(editor.title, "neqbr14h");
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
        assert_eq!((editor.title.as_str(), editor.field), ("Plan", Field::Text));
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
        assert!(
            matches!(editor.save(&changed), Save::Stale(problem) if problem.contains("changed"))
        );
        assert_eq!(editor.text, "first!");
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
        assert_eq!(editor.text, "first!");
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
        assert_eq!(editor.title, "old draft EXTRA");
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
        assert!(editor.title.is_empty(), "key-down leaves insertion to GPUI");
        assert!(editor.commit_text(None, "a"));
        assert_eq!(editor.title, "a");
        editor.key(&stroke("tab"), false, false);
        editor.marked.push_str("ni");
        assert!(editor.commit_text(Some(0..2), "你😀"));
        assert_eq!(editor.text, "你😀");
        assert!(editor.marked.is_empty());
        assert!(editor.commit_text(Some(1..3), "好"));
        assert_eq!(editor.text, "你好");
        assert_eq!(editor.title, "a");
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
        assert!(!editor.whole && editor.text.is_empty() && editor.waits());
        assert_eq!(editor.key(&stroke("x"), false, false), Typed::Kept);
        assert_eq!(editor.key(&stroke("ctrl-v"), false, false), Typed::Kept);
        assert_eq!(editor.key(&stroke("escape"), false, false), Typed::Cancel);
        assert_eq!(editor.start_read(), Some((0, FIRST, "obj_note".into())));
        assert_eq!(editor.start_read(), None, "one read at a time");
        assert!(!editor.finish_read(FIRST, whole(5, "Plan", &long)));
        assert!(editor.whole && !editor.waits());
        assert_eq!(
            (editor.title.as_str(), editor.text.as_str()),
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
        assert_eq!(editor.text, first.clone() + "!");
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
        assert_eq!(editor.text, old + "!");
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
    fn a_pending_paste_stays_before_text_typed_after_deleting_its_prefix() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "ab");
        let paste = editor.paste();
        press(&mut editor, &["backspace", "backspace"]);
        editor.commit_text(None, "XY");
        editor.pasted(paste, Some(Pasted::new("⛄".into())));
        assert_eq!(editor.title, "⛄XY");

        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "a😀");
        let paste = editor.paste();
        editor.commit_text(None, "z");
        editor.commit_text(Some(1..3), "ñ");
        editor.pasted(paste, Some(Pasted::new("⛄".into())));
        assert_eq!(editor.title, "añ⛄z");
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

        for text in [None, Some("x".repeat(NOTE_BYTES + 1))] {
            let paste = editor.paste();
            assert!(editor.defer_save());
            editor.pasted(paste, text.map(Pasted::new));
            assert!(!editor.paste_save_ready());
            assert_eq!(editor.title, "yes");
        }

        let paste = editor.paste();
        assert!(editor.defer_save());
        editor.commit_text(None, "!");
        editor.pasted(paste, Some(Pasted::new("?".into())));
        assert!(!editor.paste_save_ready());
        assert_eq!(editor.title, "yes?!");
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
        assert_eq!(editor.title, "abX\nYcd");
        assert_eq!(editor.draft_version, version + 1);
        assert!(!editor.waits());
        assert!(!editor.pasted(first, Some(Pasted::new("again".into()))));

        // Two pastes in the text land in the order asked for, whichever the clipboard answers first.
        press(&mut editor, &["tab"]);
        let (one, two) = (editor.paste(), editor.paste());
        editor.commit_text(None, "!");
        assert!(editor.pasted(two, Some(Pasted::new("2".into()))));
        assert!(editor.pasted(one, Some(Pasted::new("1".into()))));
        assert_eq!(editor.text, "12!");
        assert_eq!(editor.title, "abX\nYcd");

        // An empty clipboard brings nothing; Backspace past a paste's place puts it at the end.
        let empty = editor.paste();
        assert!(editor.pasted(empty, None));
        let late = editor.paste();
        press(&mut editor, &["backspace", "backspace"]);
        assert!(editor.pasted(late, Some(Pasted::new("é".into()))));
        assert_eq!(editor.text, "1é");
    }

    #[test]
    fn a_paste_past_what_a_note_holds_is_refused_and_says_why() {
        let mut editor = NoteEditor::create([0., 0.]);
        editor.commit_text(None, "keep");
        let paste = editor.paste();
        assert!(editor.pasted(paste, Some(Pasted::new("x".repeat(NOTE_BYTES)))));
        assert_eq!(editor.title, "keep");
        assert!(
            editor
                .notice
                .as_ref()
                .is_some_and(|notice| notice.0.starts_with("Too long to paste"))
        );
        let paste = editor.paste();
        assert!(editor.pasted(paste, Some(Pasted::new("y".repeat(NOTE_BYTES + 1)))));
        assert_eq!(editor.title, "keep");
        let paste = editor.paste();
        assert!(editor.pasted(paste, Some(Pasted::new("y".repeat(NOTE_BYTES - 4)))));
        assert_eq!(editor.title.len(), NOTE_BYTES);
    }

    #[test]
    fn altgr_types_its_character_and_a_ctrl_alt_chord_stays_kept() {
        let altgr = |key: &str, text: &str| gpui::KeyDownEvent {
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
        assert_eq!(editor.title, "€@");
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
            (editor.title.as_str(), editor.text.as_str()),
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
}
