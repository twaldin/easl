//! The note editor: a new note's title and text, or a note's own, typed in a dialog over the board.
//! It writes nothing until Save, which sends one undoable step, and Esc leaves it without writing.

use super::canvas_edit::Finished;
use super::{Availability, Viewer, center, editable, heading, modal, note_tail};
use crate::answering::byte_size;
use crate::palette::{ERROR, FOCUS_RING, HAIRLINE, INK, MUTED, RAISED, STALE, TILE};
use easl_desktop::{BoardObject, EditAction, EditOutcome, Frame, Kind, Scene, TransportError};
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
const CUT: &str = "The host lists only the start of this note, so it can't be edited here.";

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

/// The note as the editor last took it from the board: what Save writes over.
#[derive(Debug, PartialEq, Eq)]
struct Base {
    id: String,
    rev: u64,
    title: String,
    text: String,
}

impl Base {
    fn of(note: &BoardObject) -> Self {
        Self {
            id: note.id.clone(),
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
    epoch: u64,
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
}

impl NoteEditor {
    /// A new note centered on `[x, y]` on the board.
    fn create([x, y]: [f64; 2]) -> Self {
        let [w, h] = NEW_NOTE;
        Self {
            base: None,
            opened: Default::default(),
            frame: Frame {
                x: (x - w / 2.).round(),
                y: (y - h / 2.).round(),
                w,
                h,
            },
            title: String::new(),
            text: String::new(),
            draft_version: 0,
            marked: String::new(),
            field: Field::Title,
            notice: None,
            sent: None,
        }
    }

    fn edit(note: &BoardObject) -> Self {
        let base = Base::of(note);
        Self {
            opened: (base.title.clone(), base.text.clone()),
            title: base.title.clone(),
            text: base.text.clone(),
            draft_version: 0,
            marked: String::new(),
            base: Some(base),
            frame: note.frame,
            field: Field::Text,
            notice: None,
            sent: None,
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
            _ if saving || chord => return Typed::Kept,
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
                self.active_mut().push('\n');
            }
            "backspace" => {
                if !self.marked.is_empty() {
                    self.marked.clear();
                    return Typed::Changed;
                }
                if self.active_mut().pop().is_none() {
                    return Typed::Kept;
                }
            }
            // GPUI delivers both ordinary text and IME commits to the input handler.
            _ => return Typed::Input,
        }
        self.draft_version += 1;
        Typed::Changed
    }

    fn select(&mut self, field: Field) {
        if self.field != field {
            self.marked.clear();
            self.field = field;
        }
    }

    fn active(&self) -> &str {
        match self.field {
            Field::Title => &self.title,
            Field::Text => &self.text,
        }
    }

    fn active_mut(&mut self) -> &mut String {
        match self.field {
            Field::Title => &mut self.title,
            Field::Text => &mut self.text,
        }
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
        let field = self.active_mut();
        let range = range.map_or(field.len()..field.len(), |range| utf16_bytes(field, range));
        if field[range.clone()] == *text {
            return was_marked;
        }
        field.replace_range(range, text);
        self.draft_version += 1;
        true
    }

    /// Why the draft cannot go over its note as `scene` shows it, if it cannot: the note left, the
    /// host lists only its start, or it changed since the editor took it, which the editor takes up
    /// now, so that the next Save replaces it.
    fn stale(&mut self, scene: &Scene) -> Option<&'static str> {
        let base = self.base.as_mut()?;
        let Some(note) = scene
            .object(&base.id)
            .filter(|object| object.kind == Kind::Note)
        else {
            return Some(GONE);
        };
        if note.listed_start() {
            return Some(CUT);
        }
        let now = Base::of(note);
        if now == *base {
            return None;
        }
        // A late verdict has content but no current snapshot revision. Adopt the revision if
        // those fields still match; otherwise the next save needs the usual conflict check.
        let saved = base.rev == 0 && now.title == base.title && now.text == base.text;
        *base = now;
        (!saved).then_some("The note changed on the host. Save again to replace it with your text.")
    }

    fn save(&mut self, scene: &Scene) -> Save {
        let title = self.title != self.opened.0;
        let text = self.text != self.opened.1;
        if self.base.is_some() && !title && !text {
            return Save::Unchanged;
        }
        let stale = self.stale(scene);
        if let Some(problem @ (GONE | CUT)) = stale {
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

    fn submit(&mut self, epoch: u64, action: &EditAction) {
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
            epoch,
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
        self.sent.as_ref().filter(|sent| sent.epoch == epoch)?;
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
        if sent.draft_version == self.draft_version && self.marked.is_empty() {
            return true;
        }
        if let Some(id) = created {
            self.base = Some(Base {
                id: id.into(),
                rev: 0,
                title: String::new(),
                text: String::new(),
            });
        }
        if let Some(base) = &mut self.base {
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

impl EntityInputHandler for Viewer {
    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        self.editor.is_some() && !self.edits.saving()
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.editor.as_ref()?.visible_input();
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
        let editor = self.editor.as_ref()?;
        let end = editor.active().encode_utf16().count() + editor.marked.encode_utf16().count();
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
        if !self.edits.saving()
            && let Some(editor) = &mut self.editor
            && editor.commit_text(range, text)
        {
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
            && let Some(editor) = &mut self.editor
            && editor.marked != text
        {
            editor.marked.clear();
            editor.marked.push_str(text);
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

/// A field: the end of its text, where typing goes, with a caret while it has the keys.
fn text_box(viewer: &Viewer, editor: &NoteEditor, field: Field, cx: &Context<Viewer>) -> Div {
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
        .when(focused, |field| {
            let focus = viewer.keyboard.clone();
            let entity = cx.entity();
            field.relative().child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, entity), cx);
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
        })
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

    /// `e`: the editor for the selected note.
    pub(super) fn edit_note(&mut self) {
        let Some(scene) = self.edit_scene() else {
            self.edits.notice = Some("Board editing is unavailable.".into());
            return;
        };
        let Some(object) = self.selection.single().and_then(|id| scene.object(id)) else {
            return;
        };
        let editor = match object.kind {
            Kind::Note if object.listed_start() => Err(CUT),
            Kind::Note => Ok(NoteEditor::edit(object)),
            _ => Err("Only notes can be edited here."),
        };
        match editor {
            Ok(_) if self.edits.busy() => {}
            Ok(editor) => self.open_editor(editor),
            Err(problem) => self.edits.notice = Some(problem.into()),
        }
    }

    fn open_editor(&mut self, editor: NoteEditor) {
        self.editor = Some(editor);
        self.answering.release();
        self.space_down = false;
        self.drag = None;
        self.zoom_scroll = 0.;
        self.overlay_click = false;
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
            Typed::Save if held => return,
            Typed::Save => self.save_note(),
            Typed::Cancel if held => return,
            Typed::Cancel => self.close_editor(),
        }
        cx.notify();
    }

    /// Closes the editor. A key still held down from typing into it does nothing more until it
    /// comes up, though the editor closed without a key, so that it never acts on the board.
    fn close_editor(&mut self) {
        self.editor = None;
        self.latch_key();
    }

    /// Save: one write, which the editor waits for, if the board is live and the note as the
    /// editor took it. An edit that changes nothing writes nothing and closes the editor.
    fn save_note(&mut self) {
        let Some(editor) = self
            .editor
            .as_mut()
            .filter(|editor| !self.edits.busy() && editor.sent.is_none())
        else {
            return;
        };
        let Some(scene) = editable(&self.availability, &self.scene) else {
            return;
        };
        match editor.save(scene) {
            Save::Write(action) => {
                editor.notice = None;
                editor.marked.clear();
                editor.submit(scene.epoch, &action);
                let edit = self.edits.author(scene.epoch, action);
                self.send_edit(edit);
            }
            Save::Unchanged => {
                self.close_editor();
                self.edits.notice = Some("No changes to save.".into());
            }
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
            }
            Finished::Unsaved => {
                if let Some(editor) = &mut self.editor {
                    editor.sent = None;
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
                text_box(self, editor, Field::Title, cx)
                    .on_mouse_down(MouseButton::Left, field(Field::Title)),
            )
            .child(
                text_box(self, editor, Field::Text, cx)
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
                            !saving && editor.sent.is_none(),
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
                "ctrl-v",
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
        let mut editor = NoteEditor::edit(board.object("obj_note").unwrap());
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
        let mut editor = NoteEditor::edit(
            scene(vec![note(3, None, "first")])
                .object("obj_note")
                .unwrap(),
        );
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
        let long = format!("{}…", "a".repeat(400));
        assert_eq!(
            editor.save(&scene(vec![note(5, None, &long)])),
            Save::Stale(CUT)
        );
        assert_eq!(
            editor.save(&scene(vec![note(5, None, &long)])),
            Save::Stale(CUT)
        );
        assert_eq!(editor.text, "first!");
    }

    #[test]
    fn a_save_after_a_host_edit_writes_only_what_the_user_changed() {
        let opened = scene(vec![note(3, Some("Plan"), "first")]);
        let mut editor = NoteEditor::edit(opened.object("obj_note").unwrap());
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
        editor.submit(7, &action);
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
        let mut editor = NoteEditor::edit(board.object("obj_note").unwrap());
        editor.commit_text(None, " draft");
        let Save::Write(action) = editor.save(&board) else {
            panic!("changed note should write");
        };
        editor.submit(7, &action);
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
        editor.submit(8, &action);
        assert!(editor.saved(None));
    }

    #[test]
    fn conflict_retry_drops_fields_already_saved_by_the_host() {
        let original = scene(vec![note(3, Some("Plan"), "first")]);
        let mut editor = NoteEditor::edit(original.object("obj_note").unwrap());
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
}
