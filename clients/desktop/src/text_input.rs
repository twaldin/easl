//! A field's text, its caret, and what it selects: what every field that takes typing shares, the
//! text of a note on the board, an answer's note, Find's query and the switcher's filter. Every
//! place in the text is a byte offset on a character's boundary, and the keys step over, select
//! and erase characters as a reader sees them, extended grapheme clusters, so no key splits one,
//! and no place falls between the `\r` and the `\n` of a line break. A key says what it does to a
//! field ([`Key`]), and [`Waiting`] does it, which keeps the field as though each paste had landed
//! the moment it was asked for, and each Cut been taken or refused the moment it was made,
//! whatever order the clipboard answers them in.

use crate::answering::byte_size;
use crate::palette::{FOCUS_RING, INK, MUTED, SELECTED_TEXT, rgb};
use crate::viewer::zoom_text::{Shown, ZoomText};
use easl_desktop::browser_surface::Secret;
use gpui::{
    App, Bounds, ContentMask, Div, ElementId, GlobalElementId, HighlightStyle, Hsla,
    InspectorElementId, Keystroke, LayoutId, Pixels, Point, SharedString, Style, TextAlign,
    UnderlineStyle, Window, canvas, combine_highlights, div, fill, point, prelude::*, px, relative, size,
};
use std::{
    borrow::Cow,
    collections::HashMap,
    ops::Range,
    sync::atomic::{self, AtomicU64},
};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

/// How much of a field shows around its caret: at most `lines` lines and `chars` characters of
/// it, so that a long text lays out no more than a short one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shape {
    lines: usize,
    chars: usize,
}

/// A field of one line: Find's query, the switcher's filter, and a title. Up and Down are not its,
/// but Cmd+Up and Cmd+Down on macOS, to its start and end, are.
pub(crate) const LINE: Shape = Shape {
    lines: 1,
    chars: 48,
};
/// A field of lines: an answer's note, and a prompt.
pub(crate) const LINES: Shape = Shape {
    lines: 6,
    chars: 320,
};

/// The most of a paste that a field of one line takes: its first line, at most this long.
pub(crate) const LINE_BYTES: usize = 1024;

/// What a key does to a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Key {
    /// It moves the caret or the selection, or erases: [`Waiting::edit`] does it.
    Edit(Edit),
    /// Copy or Cut with nothing selected: the field's, and it does nothing.
    Kept,
    /// Copy what is selected, which is something.
    Copy,
    /// Cut what is selected, which is something ([`Waiting::cut`]).
    Cut,
    /// Paste over what is selected ([`Waiting::paste`]).
    Paste,
}

/// What a key that edits a field does, in the field as it is when it does it: a key that a paste
/// or a Cut came before does as it would had that come out at once ([`Waiting`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Edit {
    /// The caret goes there; with Shift, the selection's other end stays where it is.
    Move(To, bool),
    /// Select All.
    All,
    /// Erase what is selected, or else from the caret to there.
    Erase(To),
}

/// Where a key takes the caret, from where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum To {
    /// A character back, or on; without Shift, a selection's start, or end.
    Left,
    Right,
    /// The start of the word before it, or the end of the word after it.
    WordLeft,
    WordRight,
    /// Its line's start, or end.
    LineStart,
    LineEnd,
    /// The text's start, or end.
    Start,
    End,
    /// The line above, or below, at the column that Up and Down keep.
    Up,
    Down,
}

#[derive(Clone, Debug)]
pub(crate) struct TextInput {
    text: String,
    caret: usize,
    /// The selection's other end: the caret's own place while nothing is selected.
    anchor: usize,
    /// The column, in characters, that Up and Down keep to across shorter lines, from the first
    /// of them until another key moves the caret.
    goal: Option<usize>,
    /// Where what shows of the text starts: see [`TextInput::shown`].
    top: usize,
    shape: Shape,
    /// The most bytes it holds: typing or a paste that would take it past that changes nothing.
    limit: usize,
}

impl TextInput {
    /// `text`, with the caret at its end.
    pub fn new(text: String, shape: Shape) -> Self {
        Self::limited(text, shape, usize::MAX)
    }

    /// `text`, with the caret at its end, in a field that holds at most `limit` bytes.
    pub fn limited(text: String, shape: Shape, limit: usize) -> Self {
        let caret = text.len();
        let mut input = Self {
            text,
            caret,
            anchor: caret,
            goal: None,
            top: 0,
            shape,
            limit,
        };
        input.scroll();
        input
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn take_secret(&mut self) -> Secret {
        let text = std::mem::take(&mut self.text);
        *self = Self::limited(String::new(), self.shape, self.limit);
        Secret::new(text)
    }

    pub fn into_text(self) -> String {
        self.text
    }

    pub fn insert_secret(&mut self, at: Option<Kept>, text: &str) -> bool {
        let range = at.map_or_else(|| self.selection(), |at| at.range);
        if self.text.len() - range.len() + text.len() > self.limit {
            return false;
        }
        if self.text.capacity() == 0 && !text.is_empty() {
            self.text.reserve_exact(self.limit);
        }
        let caret = range.start + text.len();
        self.text.replace_range(range.clone(), text);
        (self.anchor, self.caret) = (caret, caret);
        self.edited(range.start);
        true
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// Where the caret is, a byte offset on a character boundary.
    pub fn caret(&self) -> usize {
        self.caret
    }

    /// Selects `range`, with the caret at its end.
    pub fn select(&mut self, range: Range<usize>) {
        (self.anchor, self.caret) = (range.start, range.end);
        self.goal = None;
    }

    /// Puts the selection's other end, and the caret, at `ends`.
    fn place(&mut self, ends: [usize; 2]) {
        [self.anchor, self.caret] = ends;
        self.goal = None;
        self.scroll();
    }

    /// What is selected, its start first: empty, at the caret, while nothing is.
    pub fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    pub fn selected(&self) -> &str {
        &self.text[self.selection()]
    }

    /// Whether the caret is at the selection's start.
    pub fn reversed(&self) -> bool {
        self.caret < self.anchor
    }

    /// Replaces all of the text, with the caret at its end.
    pub fn set(&mut self, text: String) {
        *self = Self::limited(text, self.shape, self.limit);
    }

    /// As much of `text` as the field takes at once: a field of one line, a paste's first line, at
    /// most [`LINE_BYTES`] of it, which it takes before it counts what a paste brings; a field of
    /// lines, all of it.
    pub fn fit<'a>(&self, text: &'a str) -> &'a str {
        if self.shape.lines == 1 {
            one_line(text)
        } else {
            text
        }
    }

    /// A background edit moves the selection and viewport with the text they were on.
    pub fn replace_preserving_view(&mut self, range: Range<usize>, text: &str) {
        let moved = |at: usize| {
            if at < range.start {
                at
            } else {
                range.start + text.len() + at.saturating_sub(range.end)
            }
        };
        let [anchor, caret, top] = [moved(self.anchor), moved(self.caret), moved(self.top)];
        self.text.replace_range(range, text);
        self.anchor = joined(&self.text, anchor);
        self.caret = joined(&self.text, caret);
        if self.top != 0 {
            self.top = whole_char(&self.text, top, true);
        }
        self.scroll();
    }

    /// What the field takes of `paste` ([`Self::fit`]), and how much room it counts that for: a
    /// field of one line, its first line alone; a field of lines, all of the paste, which counts
    /// for more than its text if it was too long to read whole.
    fn taking<'a, P: Paste>(&self, paste: &'a P) -> (&'a str, usize) {
        let text = self.fit(paste.text());
        let need = if self.shape.lines == 1 {
            text.len()
        } else {
            paste.len().max(text.len())
        };
        (text, need)
    }

    /// `range`, in UTF-16 units as the platform counts them, as bytes of the text: a place inside a
    /// character goes to its end, and one between the `\r` and the `\n` of a line break before them.
    pub fn utf16_range(&self, range: Range<usize>) -> Range<usize> {
        snap_range(&self.text, &utf16_bytes(&self.text, range))
    }

    pub(crate) fn same_field(&self, other: &Self) -> bool {
        (self.caret, self.anchor) == (other.caret, other.anchor) && self.text == other.text
    }

    /// The text changed from `at` on: what shows starts no later than its line, as the text before
    /// `at` is all that is sure to be as it was, then follows the caret.
    fn edited(&mut self, at: usize) {
        // An edit that brings a `\r` and a `\n` together, or a letter and the marks that combine
        // with it, leaves no end between them.
        self.caret = joined(&self.text, self.caret);
        self.anchor = joined(&self.text, self.anchor);
        self.goal = None;
        if self.top > at {
            self.top = line_start(&self.text, at);
        } else if self.top == at {
            // What it brought where what shows starts may make one character as a reader sees it
            // with what comes before: what shows starts where that does.
            self.top = whole_char(&self.text, at, true);
        }
        self.scroll();
    }

    /// What `stroke` does to the field, if it is the field's: Left, Right, Home and End, a word at
    /// a time with Ctrl (Option on macOS), to a line's ends with Cmd on macOS, Up and Down in a
    /// field of lines, to the text's ends with Cmd+Up and Cmd+Down on macOS in any field, each
    /// selecting with Shift; Backspace and Delete, a word at a time too; select all, copy, cut
    /// and paste with Ctrl or Cmd. Typing is the platform's, which commits its text.
    pub fn key(&self, stroke: &Keystroke) -> Option<Key> {
        self.key_on(stroke, cfg!(target_os = "macos"))
    }

    /// What `stroke` does to the field ([`Self::key`]), with macOS' chords if `mac`.
    fn key_on(&self, stroke: &Keystroke, mac: bool) -> Option<Key> {
        let m = stroke.modifiers;
        let key = stroke.key.as_str();
        // One shortcut modifier, Ctrl or Cmd, alone: with both, the chord is not the field's.
        if (m.control != m.platform) && !m.alt && !m.function {
            let some = !self.selection().is_empty();
            match key {
                "a" => return Some(Key::Edit(Edit::All)),
                // Cut is Ctrl+X, or Cmd+X, alone: with Shift too it erases nothing.
                "x" if m.shift => return None,
                "c" if some => return Some(Key::Copy),
                "x" if some => return Some(Key::Cut),
                "c" | "x" => return Some(Key::Kept),
                "v" => return Some(Key::Paste),
                _ => {}
            }
        }
        let plain = !(m.control || m.alt || m.platform || m.function);
        let word = !m.function
            && !m.platform
            && (if mac {
                m.alt && !m.control
            } else {
                m.control && !m.alt
            });
        let line = mac && m.platform && !(m.control || m.alt || m.function);
        if !(plain || word || line) {
            return None;
        }
        let lines = self.shape.lines > 1;
        let erase = |to| Some(Key::Edit(Edit::Erase(to)));
        let to = match key {
            "backspace" if word => return erase(To::WordLeft),
            "backspace" if line => return erase(To::LineStart),
            "backspace" => return erase(To::Left),
            "delete" if word => return erase(To::WordRight),
            "delete" if line => return erase(To::LineEnd),
            "delete" => return erase(To::Right),
            "left" if word => To::WordLeft,
            "right" if word => To::WordRight,
            "left" if line => To::LineStart,
            "right" if line => To::LineEnd,
            "left" => To::Left,
            "right" => To::Right,
            "home" if lines && !word => To::LineStart,
            "end" if lines && !word => To::LineEnd,
            "home" if !line => To::Start,
            "end" if !line => To::End,
            "up" if line => To::Start,
            "down" if line => To::End,
            "up" if lines && plain => To::Up,
            "down" if lines && plain => To::Down,
            _ => return None,
        };
        Some(Key::Edit(Edit::Move(to, m.shift)))
    }

    /// Where `to` takes the caret from where it is.
    fn reach(&mut self, to: To) -> usize {
        match to {
            To::Up => return self.vertical(false),
            To::Down => return self.vertical(true),
            _ => {}
        }
        let (text, caret) = (&self.text, self.caret);
        match to {
            To::Left => prev_char(text, caret),
            To::Right => next_char(text, caret),
            To::WordLeft => word_start(text, caret),
            To::WordRight => word_end(text, caret),
            To::LineStart => line_start(text, caret),
            To::LineEnd => line_end(text, caret),
            To::Start => 0,
            To::End | To::Up | To::Down => text.len(),
        }
    }

    /// Moves the caret `to` there, keeping the selection's other end where it is with `shift`.
    fn go(&mut self, to: To, shift: bool) {
        let selection = self.selection();
        self.caret = match to {
            To::Left if !shift && !selection.is_empty() => selection.start,
            To::Right if !shift && !selection.is_empty() => selection.end,
            _ => self.reach(to),
        };
        if !shift {
            self.anchor = self.caret;
        }
        if !matches!(to, To::Up | To::Down) {
            self.goal = None;
        }
        self.scroll();
    }

    pub fn select_all(&mut self) {
        (self.anchor, self.caret) = (0, self.text.len());
        self.goal = None;
        self.scroll();
    }

    /// What Backspace or Delete erases: what is selected, or else from the caret `to` there.
    fn erasing(&mut self, to: To) -> Range<usize> {
        let selection = self.selection();
        if !selection.is_empty() {
            return selection;
        }
        let at = self.reach(to);
        at.min(self.caret)..at.max(self.caret)
    }

    /// Where Up, or Down, takes the caret: the line above or below, at the column it keeps, in
    /// characters as a reader sees them, or that line's end if it is shorter; the text's start or
    /// end from its first or last line.
    fn vertical(&mut self, down: bool) -> usize {
        let (text, caret) = (&self.text, self.caret);
        let start = line_start(text, caret);
        let goal = *self
            .goal
            .get_or_insert_with(|| text[start..caret].graphemes(true).count());
        let from = if down {
            let end = line_end(text, caret);
            if end == text.len() {
                return end;
            }
            // Past the line break, `\n` or `\r\n`.
            next_char(text, end)
        } else {
            if start == 0 {
                return 0;
            }
            line_start(text, start - 1)
        };
        let to = line_end(text, from);
        text[from..to]
            .grapheme_indices(true)
            .nth(goal)
            .map_or(to, |(index, _)| from + index)
    }

    /// Keeps the caret in view: what shows starts no later than the caret, which it shows within
    /// its lines and characters.
    fn scroll(&mut self) {
        let Shape { lines, chars } = self.shape;
        let (text, caret) = (&self.text, self.caret);
        if caret < self.top {
            // Some of what comes before the caret on its line shows with it.
            self.top = line_start(text, caret).max(back(text, caret, chars / 4));
        }
        if let Some((index, _)) = text[self.top..caret].rmatch_indices('\n').nth(lines - 1) {
            self.top += index + 1;
        }
        if text[self.top..caret].chars().count() > chars {
            self.top = back(text, caret, chars);
        }
    }

    /// What of the text shows: from where it starts, as many of its lines and characters as the
    /// field shows, through the caret, and no part of a character as a reader sees it without the
    /// rest.
    pub fn shown(&self) -> Range<usize> {
        let Shape { lines, chars } = self.shape;
        let mut breaks = 0;
        for (count, (index, c)) in self.text[self.top..].char_indices().enumerate() {
            if count == chars || (c == '\n' && (breaks + 1) == lines) {
                let at = self.top + index;
                let end = whole_char(&self.text, at, true);
                // One that alone has more characters than the field shows shows whole, not at all.
                if end <= self.top && c != '\n' {
                    return self.top..whole_char(&self.text, at, false);
                }
                return self.top..end.max(self.top);
            }
            breaks += usize::from(c == '\n');
        }
        self.top..self.text.len()
    }
}

impl TextInput {
    /// The end of its last line with text, as much as a field shows, and where that starts.
    pub(crate) fn last_line(&self) -> (usize, Self) {
        let text = self.text.trim_end();
        let line = text.rfind('\n').map_or(0, |at| at + 1);
        let start = line.max(back(text, text.len(), self.shape.chars));
        (start, Self::new(text[start..].to_owned(), self.shape))
    }
}

/// What a paste brings to a field.
pub(crate) trait Paste {
    fn text(&self) -> &str;

    /// Before filtering out characters that do not appear in `text`.
    fn original_text(&self) -> Option<&str> {
        None
    }

    /// Whether this replaces the selection without changing its text or metadata.
    fn matches_selection(&self, taken: &str, selection: &str) -> bool {
        taken == selection
    }

    /// How much room it takes in a field: more than its text, for one too long to read whole.
    fn len(&self) -> usize {
        self.text().len()
    }

    /// Its length, as a paste that a field has no room for says it.
    fn size(&self) -> String {
        byte_size(self.len())
    }
}

impl Paste for String {
    fn text(&self) -> &str {
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditIntent {
    UserEdit,
    CaretErase,
    ChipRemoval,
    PickerReplace,
}

/// A field, with what its owner keeps in step with its text, as keys, typing, pastes and Cuts
/// change it ([`Waiting`]).
pub(crate) trait Doc: Clone {
    type Paste: Paste;

    fn input(&self) -> &TextInput;

    fn input_mut(&mut self) -> &mut TextInput;

    /// Drops characters from platform text; those characters must not appear in the result.
    fn scrub_text(&self, _text: &str) -> Option<String> {
        None
    }

    /// Whether replacing the whole field can skip earlier clipboard answers. Documents that
    /// preserve metadata on an identical replacement may need those answers even then.
    fn can_skip_before_replacement(&self) -> bool {
        true
    }

    /// Document metadata that is visible separately from the field's text and selection.
    fn same_visible_metadata(&self, _other: &Self) -> bool {
        true
    }

    /// Limit the bytes a targeted edit may remove in the current document, including on replay.
    fn constrain_removal(
        &self,
        _intent: EditIntent,
        _first: &mut Range<usize>,
        _rest: &mut [Range<usize>],
    ) {}

    /// `range` of the text is about to go.
    fn removing(&mut self, _range: Range<usize>) {}

    /// `range` of the text went.
    fn removed(&mut self, _range: Range<usize>) {}

    fn removed_with_intent(&mut self, range: Range<usize>, _intent: EditIntent) {
        self.removed(range);
    }

    /// `len` bytes went into the text at `at`: what `paste` brought, or else typed.
    fn inserted(&mut self, _at: usize, _len: usize, _paste: Option<&Self::Paste>) {}
}

impl Doc for TextInput {
    type Paste = String;

    fn input(&self) -> &TextInput {
        self
    }

    fn input_mut(&mut self) -> &mut TextInput {
        self
    }
}

/// The IDs of the pastes and Cuts of every field, in the order they were asked for.
static ASKED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn clipboard_request_id() -> u64 {
    ASKED.fetch_add(1, atomic::Ordering::Relaxed) + 1
}

/// The number of each log of what waits ([`Log::id`]).
static LOGS: AtomicU64 = AtomicU64::new(0);

/// What waits for the clipboard in a field: each paste that waits for its text, and each Cut that
/// waits to hear whether the clipboard took its text. While nothing does, it is nothing, and keys
/// change the field at once. From the first paste or Cut on, until neither waits any more, it
/// keeps the field as it was then, and each step since, in order: what each key did, each text
/// typed, each paste and each Cut. The field shows those steps done with what the clipboard
/// answered so far, a paste that waits as nothing, over what was selected, and a Cut that waits
/// as taken. Each answer does them all again, from the field as it was, with what it says: so the
/// field ends as it would had each paste landed the moment it was asked for, and each Cut been
/// taken or refused the moment it was made, whatever order the answers come in. A paste that
/// brings no text, or more than the field has room for, does nothing, and nor does a Cut that the
/// clipboard refused; a Cut that it took takes exactly the text it put on the clipboard. Whether
/// a step had room is for the answers before it to settle: until they have, typing that may not
/// fit is kept all the same. What came to nothing says so ([`Heard`]): a step that had no room,
/// also a paste longer than the field holds, once nothing before it waits, and a paste that
/// brought nothing, or a Cut that the clipboard refused, as its answer comes; but not at all if a
/// later step goes over all of the text, whatever what waits before it brings, as it did when it
/// was asked for ([`Step::sure`]), and lands there: what came to nothing is then no matter. While
/// a paste of that kind waits, what came to nothing before it waits for it to say. A step over
/// all of the text only as answers that came since it was asked for came out is not one: an
/// answer that something came to nothing may be what took it over all of the text, which is then
/// no proof of anything, whatever order the answers come in. Typing or erasing over all of the
/// text as it was asked for, and a paste of that kind that lands, leave the field the same
/// however what waits before them comes out: that waits no more, and the reads of the clipboard
/// for its pastes stop.
pub(crate) struct Waiting<D: Doc> {
    log: Option<Box<Log<D>>>,
}

impl<D: Doc> Default for Waiting<D> {
    fn default() -> Self {
        Self { log: None }
    }
}

/// What a paste or a Cut waits for, while it does.
struct Log<D: Doc> {
    /// The field as it was before every step that it keeps.
    base: D,
    /// The tag of each byte of `base`'s text: see [`Self::tags`].
    base_tags: Tags,
    steps: Vec<Step<D::Paste>>,
    /// The tag of each byte of the field's text as it shows now, which tells where it came from: a
    /// byte of the base's text, or one that a step brought, by its number, `seq`, and where in
    /// what it brought, each in 32 bits. Typing over a place that the platform names, and a taken
    /// Cut, go by tags, as places move when the steps before them come out otherwise.
    tags: Tags,
    /// How many bytes what waits may bring back, which the field shows room for: what a paste that
    /// waits replaces, and the text of a Cut that waits.
    reserved: usize,
    /// The next step's number.
    next: u64,
    /// Where the selection's ends, its other end and the caret, are as the field shows now,
    /// however what waits comes out.
    pins: [Pin; 2],
    /// What came to nothing in steps that settled, while a paste that waits after them goes over
    /// all of the text however what waits before it comes out, and may yet make it no matter.
    held: Settled,
    /// Tells it from every other log, whose tags may be the same ([`Kept`]).
    id: u64,
}

struct Step<P> {
    seq: u64,
    op: Op<P>,
    intent: EditIntent,
    /// Whether what it goes over is all of the text, however what waits before it comes out, as
    /// what the clipboard has answered so far tells.
    whole: bool,
    /// Whether it was so when it was asked for: as the keys, and the answers that had come by
    /// then, had it, and not because of an answer that came only since, which may be that
    /// something before it came to nothing.
    sure: bool,
    /// What its answer alone says came to nothing, has said so ([`Step::failed`]).
    said: bool,
}

enum Op<P> {
    Edit(Edit),
    /// The pointer puts the selection's other end, and the caret, there.
    Select([Place; 2]),
    /// Typing: `text` over what is selected, or over where the platform names.
    Type {
        at: Option<At>,
        text: String,
    },
    /// A paste over what is selected.
    Paste {
        id: u64,
        came: Came<P>,
    },
    /// A Cut of what was selected: the tags of the text it took, in order, and whether the
    /// clipboard took it, once it says.
    Cut {
        id: u64,
        took: Tags,
        taken: Option<bool>,
    },
}

/// Where typing goes that the platform names a place for.
enum At {
    /// Bytes of the text, where nothing waits: a run of them, and runs after it ([`Span::runs`]).
    Bytes(Range<usize>, Vec<Range<usize>>),
    /// Bytes by their tags ([`Span`]).
    Tags(Span),
}

/// What the clipboard brought for a paste.
enum Came<P> {
    Waiting,
    Text(P),
    Nothing,
    /// Text this long, longer than the field holds, which it takes none of.
    TooLong(String),
}

impl<P> Step<P> {
    fn id(&self) -> Option<u64> {
        match self.op {
            Op::Paste { id, .. } | Op::Cut { id, .. } => Some(id),
            _ => None,
        }
    }

    /// Whether it waits for the clipboard.
    fn waits(&self) -> bool {
        matches!(
            self.op,
            Op::Paste {
                came: Came::Waiting,
                ..
            } | Op::Cut { taken: None, .. }
        )
    }

    /// Whether it is a paste that waits, over all of the text as it was when it was asked for,
    /// which may yet make what came to nothing before it no matter.
    fn may_go_over(&self) -> bool {
        self.sure
            && matches!(
                self.op,
                Op::Paste {
                    came: Came::Waiting,
                    ..
                }
            )
    }

    /// Tells `settled` what its answer alone says came to nothing, whatever the steps before it
    /// did: a paste that brought nothing, or a Cut that the clipboard refused. Returns whether it
    /// did. A paste that had no room, also one longer than the field holds, says so as the steps
    /// settle, in their order, so that the size of the last of them is that of the last step.
    fn failed(&self, settled: &mut Settled) -> bool {
        match &self.op {
            Op::Paste {
                came: Came::Nothing,
                ..
            } => settled.empty = true,
            Op::Cut {
                taken: Some(false), ..
            } => settled.back = true,
            _ => return false,
        }
        true
    }
}

/// Where an end of the selection is however what waits comes out: at the text's start, at its
/// end, at both, as in a text that is empty, or at neither for sure.
#[derive(Clone, Copy, Debug, Default)]
struct Pin {
    start: bool,
    end: bool,
}

impl Pin {
    const START: Self = Self {
        start: true,
        end: false,
    };
    const END: Self = Self {
        start: false,
        end: true,
    };

    /// The ends of what `input` selects, as they are.
    fn of(input: &TextInput) -> [Self; 2] {
        [input.anchor, input.caret].map(|at| Self {
            start: at == 0,
            end: at == input.len(),
        })
    }

    /// Where it is both as it is and as `other` is.
    fn meet(self, other: Self) -> Self {
        Self {
            start: self.start && other.start,
            end: self.end && other.end,
        }
    }
}

/// Whether a selection whose ends are at `pins` is all of the text.
fn whole([anchor, caret]: [Pin; 2]) -> bool {
    (anchor.start && caret.end) || (anchor.end && caret.start)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Tags {
    bytes: Vec<u64>,
    // An unchanged replacement keeps the byte's identity. Its source offset is a fallback
    // for anchors if replay turns the same step into a real replacement, or vice versa.
    sources: Vec<(u64, u64)>,
}

impl Tags {
    fn capture(&mut self, live: &Self, range: Range<usize>, place: Option<Place>) {
        self.bytes.extend_from_slice(&live.bytes[range]);
        self.bytes.sort_unstable();
        self.sources.extend(live.sources.iter().copied().filter(|(id, _)| {
            self.bytes.binary_search(id).is_ok()
                || place.is_some_and(|at| at.after == Some(*id) || at.before == Some(*id))
        }));
        self.sources.sort_unstable();
        self.sources.dedup();
    }

    fn locate(&self, id: u64, find: impl Fn(u64) -> Option<usize>) -> Option<usize> {
        find(id).or_else(|| {
            let end = self.sources.partition_point(|&(byte, _)| byte <= id);
            self.sources[..end].iter().rev().take_while(|&&(byte, _)| byte == id)
                .find_map(|&(_, source)| find(source))
        })
    }

    fn position(&self, id: u64) -> Option<usize> {
        let id = self.sources.iter().find(|&&(_, source)| source == id)
            .map_or(id, |&(byte, _)| byte);
        self.bytes.iter().position(|&byte| byte == id)
    }

    fn runs(&self, of: &Self) -> Vec<Range<usize>> {
        if of.bytes.is_empty() {
            return Vec::new();
        }
        if self.sources.is_empty() && of.sources.is_empty() {
            return runs(self.bytes.iter().enumerate()
                .filter(|(_, tag)| of.bytes.binary_search(tag).is_ok()).map(|(index, _)| index));
        }
        let mut positions = HashMap::with_capacity(self.bytes.len() + self.sources.len());
        positions.extend(self.bytes.iter().copied().zip(0..));
        for &(byte, source) in &self.sources {
            if let Some(&at) = positions.get(&byte) {
                positions.insert(source, at);
            }
        }
        let mut indices: Vec<_> = of.bytes.iter()
            .filter_map(|&id| of.locate(id, |tag| positions.get(&tag).copied()))
            .collect();
        indices.sort_unstable();
        indices.dedup();
        runs(indices)
    }
}

/// A place in the text, by the tags of the bytes on either side of it ([`Log::tags`]): after the
/// one before it, if that is still there, else before the one after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    after: Option<u64>,
    before: Option<u64>,
}

impl Place {
    /// Where `range` of the bytes tagged `tags` is, between the bytes on either side of it.
    fn around(tags: &[u64], range: &Range<usize>) -> Self {
        Self {
            after: range.start.checked_sub(1).map(|index| tags[index]),
            before: tags.get(range.end).copied(),
        }
    }

    /// Where it is among `tags`: None if both bytes went.
    fn locate(&self, tags: &Tags, captured: &Tags) -> Option<usize> {
        let find = |tag| captured.locate(tag, |id| tags.position(id));
        self.after
            .and_then(find)
            .map(|index| index + 1)
            .or_else(|| self.before.and_then(find))
            .or(match (self.after, self.before) {
                (None, _) => Some(0),
                (_, None) => Some(tags.bytes.len()),
                _ => None,
            })
    }
}

/// Bytes of the text by their tags ([`Log::tags`]): those that a range covers, sorted, and where
/// the range is ([`Place`]). What goes over them goes over those of them that are left, and only
/// those, in place of the first, whatever came between them since; or else, if none are left,
/// where they were: never over a byte that they did not cover.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Span {
    tags: Tags,
    at: Place,
}

impl Span {
    /// `range` of the bytes tagged `tags`.
    fn of(tags: &Tags, range: &Range<usize>) -> Self {
        let at = Place::around(&tags.bytes, range);
        let mut covered = Tags::default();
        covered.capture(tags, range.clone(), Some(at));
        Self { tags: covered, at }
    }

    /// Where it is among `tags`, the tags of `input`'s text: the first run of its bytes that are
    /// left, and the runs after it; or else, if none are, where they were, at the caret should
    /// the bytes on either side of them have gone too, and out of the inside of a `\r\n`.
    fn runs(&self, tags: &Tags, input: &TextInput) -> (Range<usize>, Vec<Range<usize>>) {
        let mut runs = tags.runs(&self.tags);
        if runs.is_empty() {
            let at = snap(&input.text, self.at.locate(tags, &self.tags).unwrap_or(input.caret));
            return (at..at, runs);
        }
        let first = runs.remove(0);
        (first, runs)
    }

    /// What of `input`'s text, whose bytes are tagged `tags`, it is: from the first of its bytes
    /// that are left through the last, or else where they were ([`Self::runs`]), out of the
    /// inside of a `\r\n`.
    fn range(&self, tags: &Tags, input: &TextInput) -> Range<usize> {
        let (first, rest) = self.runs(tags, input);
        let end = rest.last().map_or(first.end, |last| last.end);
        snap_range(&input.text, &(first.start..end))
    }

    /// It, widened over `range` of `input`'s text, whose bytes are tagged `tags`, as an input
    /// method widens what it composes over more of the field: the bytes of `range` on either
    /// side of what it is now ([`Self::range`]) are its own too, and it is where all of it is.
    fn widened(mut self, tags: &Tags, range: &Range<usize>, input: &TextInput) -> Self {
        let now = self.range(tags, input);
        if now.start <= range.start && range.end <= now.end {
            return self;
        }
        let [start, end] = [now.start, now.end].map(|at| at.clamp(range.start, range.end));
        self.at = Place::around(&tags.bytes, &(range.start.min(now.start)..range.end.max(now.end)));
        self.tags.capture(tags, range.start..start, Some(self.at));
        self.tags.capture(tags, end..range.end, None);
        self
    }
}

/// The contiguous runs of sorted, distinct byte positions.
fn runs(positions: impl IntoIterator<Item = usize>) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    for index in positions {
        match runs.last_mut() {
            Some(run) if run.end == index => run.end += 1,
            _ => runs.push(index..index + 1),
        }
    }
    runs
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Places {
    Fixed(u64, Span),
    Tagged(u64, Span),
    Split(Range<usize>, Vec<Range<usize>>),
}

/// Bytes of a field that something outside the field holds on to while what waits lands, as what
/// an input method composes over a range the platform names replaces ([`Waiting::came`]): by the
/// tags of the bytes it covers, and of those on either side of it ([`Span`]), taken as the first
/// answer under it comes. Once that log ends, only the surviving runs are kept, so the commit
/// still replaces those bytes and nothing that came between them.
/// Widening the range adds the bytes it covers on either side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Kept {
    pub range: Range<usize>,
    places: Option<Places>,
}

impl Kept {
    /// `range`, by its bytes as the field shows them now.
    pub fn new(range: Range<usize>) -> Self {
        Self {
            range,
            places: None,
        }
    }
}

/// What a step did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Did {
    /// It changed the text.
    Changed,
    /// Same bytes and metadata; only the selection moved.
    Selected,
    /// It left the text as it was.
    Kept,
    /// It would take the field past what it holds.
    Full,
}

impl Did {
    pub fn redraw(self) -> bool {
        matches!(self, Self::Changed | Self::Selected)
    }
}

/// A field that steps go through: with the tag of each byte of its text while something waits.
struct Field<'a, D: Doc> {
    doc: &'a mut D,
    tags: Option<&'a mut Tags>,
    /// See [`Log::reserved`].
    reserved: usize,
    /// What came to nothing in it.
    settled: Settled,
}

impl<D: Doc> Field<'_, D> {
    /// Replaces `range` with `text` from `source`, brought by `paste` if any: the caret goes
    /// after it, and nothing is selected.
    fn splice(
        &mut self,
        range: Range<usize>,
        text: &str,
        source: &str,
        seq: u64,
        paste: Option<&D::Paste>,
        intent: EditIntent,
    ) {
        let at = range.start;
        if !range.is_empty() {
            self.doc.removing(range.clone());
            self.doc.input_mut().text.replace_range(range.clone(), "");
            self.doc.removed_with_intent(range.clone(), intent);
        }
        if !text.is_empty() {
            self.doc.input_mut().text.insert_str(at, text);
            self.doc.inserted(at, text.len(), paste);
        }
        if let Some(tags) = self.tags.as_deref_mut() {
            let offsets = source_offsets(text, source);
            tags.bytes.splice(range, offsets.map(|offset| byte_tag(seq, offset)));
        }
        let input = self.doc.input_mut();
        (input.caret, input.anchor) = (at + text.len(), at + text.len());
        input.edited(at);
    }

    fn unchanged(&mut self, at: usize, text: &str, source: &str, seq: u64, exact_source: bool) -> Did {
        if let Some(tags) = self.tags.as_deref_mut() {
            let offsets = source_offsets(text, source);
            tags.sources.extend(offsets.enumerate().map(|(index, offset)| {
                let index = if exact_source { offset } else { index };
                (tags.bytes[at + index], byte_tag(seq, offset))
            }));
        }
        let input = self.doc.input_mut();
        let len = if exact_source { source.len() } else { text.len() };
        let caret = joined(&input.text, at + len);
        if (input.caret, input.anchor) != (caret, caret) {
            input.select(caret..caret);
            input.scroll();
            Did::Selected
        } else {
            Did::Kept
        }
    }

    /// Whether `more` bytes fit in place of `less`, with the room that what waits keeps: over all
    /// of the text, which takes what waits with it however that comes out, without.
    fn fits(&self, less: usize, more: usize, whole: bool) -> bool {
        let input = self.doc.input();
        let kept = if whole {
            0
        } else {
            (input.len() - less).saturating_add(self.reserved)
        };
        kept.saturating_add(more) <= input.limit
    }

    /// Erases the bytes tagged `took`, sorted: what a Cut took, which earlier steps that came out
    /// otherwise than the field showed may have parted. Returns how many bytes it erased.
    fn take(&mut self, took: &Tags, seq: u64, intent: EditIntent) -> usize {
        let Some(tags) = self.tags.as_deref() else {
            return 0;
        };
        let mut erased = 0;
        // From the last, so that the caret ends where the first was.
        for run in tags.runs(took).into_iter().rev() {
            erased += run.len();
            self.splice(run, "", "", seq, None, intent);
        }
        erased
    }

    /// Does step `seq`, `op`, over what is selected, which is all of the text however what waits
    /// comes out if `whole`.
    fn step(&mut self, seq: u64, op: &Op<D::Paste>, whole: bool, intent: EditIntent) -> Did {
        let selection = self.doc.input().selection();
        let changed = |changed: bool| if changed { Did::Changed } else { Did::Kept };
        match op {
            Op::Edit(Edit::Move(to, shift)) => {
                self.doc.input_mut().go(*to, *shift);
                Did::Kept
            }
            Op::Edit(Edit::All) => {
                self.doc.input_mut().select_all();
                Did::Kept
            }
            Op::Select(ends) => {
                if let Some(tags) = self.tags.as_deref() {
                    let input = self.doc.input();
                    let ends = ends.map(|end| {
                        snap(&input.text, end.locate(tags, &Tags::default()).unwrap_or(input.caret))
                    });
                    self.doc.input_mut().place(ends);
                }
                Did::Kept
            }
            Op::Edit(Edit::Erase(to)) => {
                let range = self.doc.input_mut().erasing(*to);
                if range.is_empty() {
                    return Did::Kept;
                }
                let intent = if selection.is_empty() { EditIntent::CaretErase } else { intent };
                self.splice(range, "", "", seq, None, intent);
                Did::Changed
            }
            Op::Type { at, text } => {
                // Over bytes that the platform names, only those go, whatever is selected: those
                // of them that are left, which earlier steps that came out otherwise than the
                // field showed may have parted, with `text` in place of the first ([`Span`]).
                let (mut range, mut rest) = match at {
                    None => (selection, Vec::new()),
                    Some(At::Bytes(range, rest)) => (range.clone(), rest.clone()),
                    Some(At::Tags(span)) => match self.tags.as_deref() {
                        Some(tags) => span.runs(tags, self.doc.input()),
                        None => (selection, Vec::new()),
                    },
                };
                self.doc.constrain_removal(intent, &mut range, &mut rest);
                let before = &self.doc.input().text[range.clone()];
                if rest.is_empty() && before == text {
                    return self.unchanged(range.start, text, text, seq, false);
                }
                let scrubbed = self.doc.scrub_text(text);
                if let Some(clean) = scrubbed.as_deref() && rest.is_empty() && clean == before {
                    return self.unchanged(range.start, clean, text, seq, false);
                }
                let source = text;
                let text = scrubbed.as_deref().unwrap_or(source);
                let less = range.len() + rest.iter().map(ExactSizeIterator::len).sum::<usize>();
                if !self.fits(less, text.len(), whole && at.is_none()) {
                    self.settled.full = true;
                    return Did::Full;
                }
                let input = self.doc.input();
                let end = rest.last().map_or(range.end, |run| run.end);
                let kept = std::iter::once(&range).chain(&rest).zip(&rest)
                    .flat_map(|(left, right)| input.text[left.end..right.start].bytes());
                if !rest.is_empty() && less == text.len()
                    && input.text[range.start..end].bytes().eq(text.bytes().chain(kept))
                {
                    return self.unchanged(range.start, text, source, seq, false);
                }
                for run in rest.into_iter().rev().filter(|run| !run.is_empty()) {
                    self.splice(run, "", "", seq, None, intent);
                }
                self.splice(range, text, source, seq, None, intent);
                Did::Changed
            }
            Op::Paste { came, .. } => {
                // What its answer alone says came to nothing says so of itself ([`Step::failed`]).
                let paste = match came {
                    Came::Text(paste) => paste,
                    Came::Nothing => return Did::Kept,
                    Came::TooLong(size) => {
                        self.settled.refused.push(size.clone());
                        return Did::Full;
                    }
                    Came::Waiting => {
                        // A paste that waits shows as nothing, over what it replaces, which comes
                        // back should it bring nothing.
                        self.reserved += selection.len();
                        if selection.is_empty() {
                            return Did::Kept;
                        }
                        self.splice(selection, "", "", seq, None, intent);
                        return Did::Changed;
                    }
                };
                let (text, need) = self.doc.input().taking(paste);
                // What it counts for, before what of it the field would take: a paste too long to
                // read whole may bring no text of its start at all.
                if !self.fits(selection.len(), need, whole) {
                    self.settled.refused.push(paste.size());
                    return Did::Full;
                }
                let original = paste.original_text();
                let selected = self.doc.input().selected();
                if let Some(original) = original.filter(|&text| text == selected) {
                    return self.unchanged(selection.start, text, original, seq, true);
                }
                if text.is_empty() {
                    self.settled.empty = true;
                    return Did::Kept;
                }
                let source = original.unwrap_or(text);
                if paste.matches_selection(text, selected) {
                    return self.unchanged(selection.start, text, source, seq, false);
                }
                self.splice(selection, text, source, seq, Some(paste), intent);
                Did::Changed
            }
            Op::Cut { took, taken, .. } => {
                if *taken == Some(false) {
                    return Did::Kept;
                }
                let erased = self.take(took, seq, intent);
                if taken.is_none() {
                    self.reserved += erased;
                }
                changed(erased != 0)
            }
        }
    }
}

fn byte_tag(seq: u64, offset: usize) -> u64 {
    seq << 32 | offset as u64
}

fn source_offsets<'a>(text: &'a str, source: &'a str) -> impl Iterator<Item = usize> + 'a {
    let direct = source.as_ptr() == text.as_ptr() || source.len() == text.len();
    let (prefix, filtered) = if direct { (text.len(), "") } else { (0, source) };
    let mut kept = text.chars().peekable();
    (0..prefix).chain(filtered.char_indices().filter_map(move |(at, ch)| {
        kept.next_if_eq(&ch).map(|_| at..at + ch.len_utf8())
    }).flatten().take(text.len()))
}

/// A field as a run of the steps left it.
struct Run<D> {
    doc: D,
    tags: Tags,
    reserved: usize,
    settled: Settled,
}

/// What came to nothing in the steps that an answer settled: the size of each paste that had no
/// room, whether something typed had none, whether a paste brought nothing, and whether the
/// clipboard refused a Cut, whose text is back.
#[derive(Default)]
struct Settled {
    refused: Vec<String>,
    full: bool,
    empty: bool,
    back: bool,
}

impl Settled {
    fn add(&mut self, other: Self) {
        self.refused.extend(other.refused);
        self.full |= other.full;
        self.empty |= other.empty;
        self.back |= other.back;
    }
}

impl<D: Doc> Log<D> {
    fn new(doc: &D) -> Self {
        let tags = Tags { bytes: (0..doc.input().len() as u64).collect(), ..Tags::default() };
        Self {
            base: doc.clone(),
            base_tags: tags.clone(),
            steps: Vec::new(),
            tags,
            reserved: 0,
            next: 1,
            pins: Pin::of(doc.input()),
            held: Settled::default(),
            id: LOGS.fetch_add(1, atomic::Ordering::Relaxed),
        }
    }

    /// Whether a paste or a Cut still waits for the clipboard.
    fn waits(&self) -> bool {
        self.steps.iter().any(Step::waits)
    }

    /// How many steps come before the first that waits: what they do is settled.
    fn settled(&self) -> usize {
        self.steps
            .iter()
            .position(Step::waits)
            .unwrap_or(self.steps.len())
    }

    /// Whether `paste`, over all of the text, lands: it brings text that the field has room for.
    fn lands(&self, paste: &D::Paste) -> bool {
        let input = self.base.input();
        let (text, need) = input.taking(paste);
        !text.is_empty() && need <= input.limit
    }

    /// Where the selection's ends are once `op` is done over what is selected while they are at
    /// `pins`, which is all of the text if `whole`, however what waits, the step itself included,
    /// comes out. Select All, and the keys that go to the text's ends, take them there; a key that
    /// goes on toward an end that the caret is at leaves it there, and Left or Right without
    /// Shift goes to the end of what is selected that is at the text's start or end; erasing what
    /// is selected, or typing over it, leaves the caret, and nothing selected, where what it went
    /// over started, so at the text's end if what it went over ended there, and at its start if
    /// it started there and nothing was typed; a paste that lands leaves it at the text's end if
    /// what it went over ended there; a paste that brought nothing, or a Cut that the clipboard
    /// refused, leaves them where they were. Anything else may take them anywhere.
    fn pinned(&self, pins: [Pin; 2], op: &Op<D::Paste>, whole: bool) -> [Pin; 2] {
        let [anchor, caret] = pins;
        // What is selected starts, or ends, at the text's start, or its end, if either end of it
        // does: nothing is selected while both are in the same place.
        let start = anchor.start || caret.start;
        let end = anchor.end || caret.end;
        let lost = [Pin::default(); 2];
        match op {
            Op::Edit(Edit::All) => [Pin::START, Pin::END],
            Op::Edit(Edit::Move(to, shift)) => {
                let caret = match to {
                    To::Start => Pin::START,
                    To::End => Pin::END,
                    To::Right | To::WordRight | To::LineEnd | To::Down if caret.end => caret,
                    To::Left | To::WordLeft | To::LineStart | To::Up if caret.start => caret,
                    To::Right if !shift && anchor.end => Pin::END,
                    To::Left if !shift && anchor.start => Pin::START,
                    _ => Pin::default(),
                };
                [if *shift { anchor } else { caret }, caret]
            }
            Op::Select(_) => lost,
            Op::Edit(Edit::Erase(_)) => [Pin { start, end }; 2],
            Op::Type { at: None, text } => {
                let typed = [Pin {
                    start: start && text.is_empty(),
                    end,
                }; 2];
                // Typing that may have no room leaves them where they were: over all of the
                // text, it has room.
                if whole {
                    typed
                } else {
                    [typed[0].meet(anchor), typed[1].meet(caret)]
                }
            }
            Op::Type { .. } => lost,
            Op::Paste { came, .. } => {
                let landed = [Pin { start: false, end }; 2];
                match came {
                    Came::Nothing | Came::TooLong(_) => pins,
                    Came::Text(paste) if whole && self.lands(paste) => landed,
                    Came::Text(paste) if whole && paste.original_text().is_none() => pins,
                    // Filtered-empty text can still land on an identical selection.
                    Came::Text(_) | Came::Waiting => {
                        [landed[0].meet(anchor), landed[1].meet(caret)]
                    }
                }
            }
            // A taken Cut takes only the bytes it took, which need not be all that was selected.
            Op::Cut { taken, .. } => {
                if *taken == Some(false) {
                    pins
                } else {
                    lost
                }
            }
        }
    }

    /// Takes up what the clipboard has answered since the steps were recorded: where the
    /// selection's ends are before each step, from the base on, and so whether it goes over all
    /// of the text, which an answer may settle, and where they are now.
    fn repin(&mut self) {
        let mut pins = Pin::of(self.base.input());
        for index in 0..self.steps.len() {
            let whole = whole(pins);
            pins = self.pinned(pins, &self.steps[index].op, whole);
            self.steps[index].whole = whole;
        }
        self.pins = pins;
    }

    /// Whether `step` leaves the field the same however what waited before it when it was asked
    /// for comes out: over all of the text then ([`Step::sure`]), it types, it erases, or it
    /// pastes text that lands.
    fn overwrites(&self, step: &Step<D::Paste>) -> bool {
        step.sure
            && match &step.op {
                Op::Edit(Edit::Erase(_)) => true,
                Op::Type { at: None, .. } => self.base.can_skip_before_replacement(),
                Op::Paste {
                    came: Came::Text(paste),
                    ..
                } => self.base.can_skip_before_replacement() && self.lands(paste),
                _ => false,
            }
    }

    /// Does the first `count` steps again, from the base, each paste and Cut as it came.
    fn run(&self, count: usize, same_paste: &mut Option<(u64, bool)>) -> Run<D> {
        let mut doc = self.base.clone();
        let mut tags = self.base_tags.clone();
        let mut field = Field {
            doc: &mut doc,
            tags: Some(&mut tags),
            reserved: 0,
            settled: Settled::default(),
        };
        for step in &self.steps[..count] {
            let did = field.step(step.seq, &step.op, step.whole, step.intent);
            if let Some((answer, same)) = same_paste
                && step.id() == Some(*answer)
            {
                *same = matches!(step.op, Op::Paste { .. }) && did != Did::Changed;
            }
            if !step.said {
                step.failed(&mut field.settled);
            }
        }
        let Field {
            reserved, settled, ..
        } = field;
        Run {
            doc,
            tags,
            reserved,
            settled,
        }
    }

    /// Makes the first `count` steps part of the base, reporting what came to nothing in them.
    fn drain(&mut self, count: usize, settled: &mut Settled, same_paste: &mut Option<(u64, bool)>) {
        if count == 0 {
            return;
        }
        let run = self.run(count, same_paste);
        settled.add(run.settled);
        (self.base, self.base_tags) = (run.doc, run.tags);
        self.steps.drain(..count);
    }

    /// Lets go of the first `count` steps, the last of which leaves the field the same however
    /// what waited before it comes out ([`Self::overwrites`]): what waited goes, and its reads of
    /// the clipboard stop.
    fn let_go(&mut self, count: usize, same_paste: &mut Option<(u64, bool)>) {
        for step in &self.steps[..count] {
            if let Op::Paste {
                id,
                came: Came::Waiting,
            } = step.op
            {
                crate::clipboard::forget(id);
            }
        }
        self.drain(count, &mut Settled::default(), same_paste);
    }

    /// What `range` of the field, as `input` shows it, covers ([`Span`]), with the bytes that
    /// `held` holds on to, if they are of this log: those, and the bytes of `range` besides, as
    /// what an input method composes widened over them ([`Span::widened`]).
    fn span(&self, input: &TextInput, range: &Range<usize>, held: Option<Places>) -> Span {
        match held {
            Some(Places::Tagged(log, span)) if log == self.id => {
                span.widened(&self.tags, range, input)
            }
            _ => Span::of(&self.tags, range),
        }
    }

    /// Does every step again, with what the clipboard answered so far, into `doc`, which shows it.
    /// Those before the first that waits become the base, and what came to nothing in them is
    /// settled, unless a paste that waits after them went over all of the text when it was asked
    /// for, which may yet make it no matter; so do those up to the last that leaves the field the
    /// same however what waited before it then comes out ([`Self::overwrites`]), where what came
    /// to nothing is no matter, what waited goes, and its reads of the clipboard stop. What is in
    /// `keep` follows the bytes it covers ([`Kept`]).
    fn redo(&mut self, doc: &mut D, keep: &mut [Kept], answer: Option<u64>) -> Heard {
        let mut same_paste = answer.map(|id| (id, false));
        for kept in keep.iter_mut() {
            if matches!(&kept.places, Some(Places::Fixed(log, _)) if *log == self.id) {
                continue;
            }
            let span = self.span(doc.input(), &kept.range, kept.places.take());
            kept.places = Some(Places::Tagged(self.id, span));
        }
        let mut settled = std::mem::take(&mut self.held);
        loop {
            self.repin();
            if let Some(last) = self.steps.iter().rposition(|step| self.overwrites(step)) {
                self.let_go(last + 1, &mut same_paste);
                settled = Settled::default();
            }
            // Settled, the steps leave the field as it is, which may tell more of the next ones.
            let count = self.settled();
            if count == 0 {
                break;
            }
            self.drain(count, &mut settled, &mut same_paste);
        }
        // What came to nothing in the steps that settled waits for the last paste after them
        // that may yet go over all of the text; what its answer alone says came to nothing, in
        // steps that wait after a step that waits, says so at once, unless such a paste waits
        // after it.
        let last = self.steps.iter().rposition(Step::may_go_over);
        if last.is_some() {
            self.held = std::mem::take(&mut settled);
        }
        for step in &mut self.steps[last.map_or(0, |last| last + 1)..] {
            if !step.said {
                step.said = step.failed(&mut settled);
            }
        }
        let run = self.run(self.steps.len(), &mut same_paste);
        let (was, now) = (doc.input(), run.doc.input());
        let field_changed = !was.same_field(now);
        let changed = field_changed || was.goal != now.goal
            || !doc.same_visible_metadata(&run.doc);
        let waits = self.waits();
        for kept in keep.iter_mut() {
            if let Some(Places::Tagged(_, span) | Places::Fixed(_, span)) = &kept.places {
                let (first, rest) = span.runs(&run.tags, now);
                let end = rest.last().map_or(first.end, |run| run.end);
                kept.range = snap_range(now.text(), &(first.start..end));
                if !waits {
                    kept.places = (!rest.is_empty()).then_some(Places::Split(first, rest));
                }
            }
        }
        *doc = run.doc;
        (self.tags, self.reserved) = (run.tags, run.reserved);
        Heard {
            field_changed,
            changed,
            paste_kept_text: same_paste.is_some_and(|(_, same)| same),
            refused: settled.refused.pop(),
            full: settled.full,
            empty: settled.empty,
            back: settled.back,
        }
    }
}

/// What the clipboard's answer did to the field ([`Waiting::came`]), and what came to nothing
/// once nothing before it waited, unless a later step made it no matter ([`Waiting`]).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Heard {
    /// Its text, caret, or selection changed.
    pub field_changed: bool,
    /// Its field, vertical navigation goal, or visible document metadata changed.
    pub changed: bool,
    /// The answered paste left the text as it was before its provisional deletion.
    pub paste_kept_text: bool,
    /// The size of a paste that the field had no room for, which landed nowhere.
    pub refused: Option<String>,
    /// Something typed had no room, and went nowhere.
    pub full: bool,
    /// A paste brought no text that the field takes.
    pub empty: bool,
    /// The clipboard did not take a Cut's text: it is back.
    pub back: bool,
}

impl<D: Doc> Waiting<D> {
    /// The log of what waits, begun with the field as it is if nothing waited.
    fn begin(&mut self, doc: &D) -> &mut Log<D> {
        self.log.get_or_insert_with(|| Box::new(Log::new(doc)))
    }

    /// Does `op` to `doc`, and keeps it if something waits, typing that may not fit, as the field
    /// shows, all the same. A step that leaves the field the same however every answer comes out
    /// ([`Log::overwrites`]) lets go of every step: what waited goes, and its reads of the
    /// clipboard stop.
    fn record(&mut self, doc: &mut D, op: Op<D::Paste>, intent: EditIntent) -> Did {
        let Some(log) = self.log.as_deref_mut() else {
            let mut field = Field {
                doc,
                tags: None,
                reserved: 0,
                settled: Settled::default(),
            };
            return field.step(0, &op, false, intent);
        };
        let whole = whole(log.pins);
        let seq = log.next;
        log.next += 1;
        let unselected = doc.input().selection().is_empty();
        let mut field = Field {
            doc: &mut *doc,
            tags: Some(&mut log.tags),
            reserved: log.reserved,
            settled: Settled::default(),
        };
        let did = field.step(seq, &op, whole, intent);
        // Preserve an applied caret erase across rollback. A no-op can still reach a
        // selection on replay, for example when a Shift move was clamped at the end.
        let intent = if unselected && did == Did::Changed && matches!(op, Op::Edit(Edit::Erase(_))) {
            EditIntent::CaretErase
        } else {
            intent
        };
        log.reserved = field.reserved;
        log.pins = log.pinned(log.pins, &op, whole);
        let step = Step {
            seq,
            op,
            intent,
            whole,
            sure: whole,
            said: false,
        };
        if !log.overwrites(&step) {
            log.steps.push(step);
            return did;
        }
        for step in &log.steps {
            if let Op::Paste {
                id,
                came: Came::Waiting,
            } = step.op
            {
                crate::clipboard::forget(id);
            }
        }
        self.log = None;
        did
    }

    /// Does a key's `edit` to `doc`: whether it changed the text.
    pub fn edit(&mut self, doc: &mut D, edit: Edit) -> bool {
        self.record(doc, Op::Edit(edit), EditIntent::UserEdit) == Did::Changed
    }

    /// Selects from `anchor` to the caret at `caret`, places in the text as it shows, by what is
    /// around them there, wherever what waits takes that.
    pub fn select(&mut self, doc: &mut D, anchor: usize, caret: usize) {
        let ends = [anchor, caret].map(|at| snap(doc.input().text(), at));
        if let Some(log) = &self.log {
            let ends = ends.map(|at| Place::around(&log.tags.bytes, &(at..at)));
            self.record(doc, Op::Select(ends), EditIntent::UserEdit);
        } else {
            doc.input_mut().place(ends);
        }
    }

    /// Types `text` over `at`, bytes of the text as it shows that the platform names, by the
    /// bytes they were when it named them if they were kept ([`Kept`]), over those of them that
    /// are left once what waits lands, and no others ([`Span`]), or else over what is selected:
    /// whether the field needs a redraw; None, and nothing changes, if it has no room.
    /// While something waits, typing is kept even if it shows no room for it yet, unless it is
    /// longer than the field holds, and whether it had room is for the answers to settle
    /// ([`Heard::full`]).
    pub fn type_text(&mut self, doc: &mut D, at: Option<Kept>, text: &str) -> Option<bool> {
        self.type_with_intent(doc, at, text, EditIntent::UserEdit).map(Did::redraw)
    }

    pub fn type_with_intent(
        &mut self,
        doc: &mut D,
        at: Option<Kept>,
        text: &str,
        intent: EditIntent,
    ) -> Option<Did> {
        if text.len() > doc.input().limit
            && doc.scrub_text(text).is_none_or(|text| text.len() > doc.input().limit)
        {
            return None;
        }
        let at = at.map(|at| match (&self.log, at.places) {
            (Some(log), places) => At::Tags(log.span(doc.input(), &at.range, places)),
            (None, Some(Places::Split(mut first, mut rest))) => {
                let last = rest.last_mut().unwrap();
                let now = snap_range(doc.input().text(), &(first.start..last.end));
                if at.range.start < now.start {
                    first.start = at.range.start;
                }
                if now.end < at.range.end {
                    last.end = at.range.end;
                }
                At::Bytes(first, rest)
            }
            (None, _) => At::Bytes(at.range, Vec::new()),
        });
        let text = text.to_owned();
        let waits = self.log.is_some();
        match self.record(doc, Op::Type { at, text }, intent) {
            Did::Full if !waits => None,
            did => Some(did),
        }
    }

    /// Inserts a paste already available to the field, including its document metadata.
    pub fn insert_paste(&mut self, doc: &mut D, paste: D::Paste, intent: EditIntent) -> bool {
        self.record(
            doc,
            Op::Paste {
                id: clipboard_request_id(),
                came: Came::Text(paste),
            },
            intent,
        ) == Did::Changed
    }

    /// Tracks exactly these bytes through later clipboard replies, without widening the range.
    pub(crate) fn keep(&mut self, doc: &D, range: Range<usize>) -> Kept {
        let log = self.begin(doc);
        let places = Some(Places::Fixed(log.id, Span::of(&log.tags, &range)));
        Kept { range, places }
    }

    /// Ctrl+V: a paste over what is selected, which shows as nothing until the clipboard answers
    /// it ([`Self::came`]). Its ID.
    pub fn paste(&mut self, doc: &mut D) -> u64 {
        let id = clipboard_request_id();
        self.begin(doc);
        self.record(
            doc,
            Op::Paste {
                id,
                came: Came::Waiting,
            },
            EditIntent::UserEdit,
        );
        id
    }

    /// Ctrl+X: what is selected, which is something, goes at once, and comes back as though it
    /// never went unless the clipboard takes it ([`Self::came`]). Its ID.
    pub fn cut(&mut self, doc: &mut D) -> u64 {
        let id = clipboard_request_id();
        let log = self.begin(doc);
        let mut took = Tags::default();
        took.capture(&log.tags, doc.input().selection(), None);
        self.record(
            doc,
            Op::Cut {
                id,
                took,
                taken: None,
            },
            EditIntent::UserEdit,
        );
        id
    }

    /// The clipboard answered `id`: a paste with `answer`, its text, or with nothing; a Cut with
    /// its text, refused, or with nothing, taken. The field does every step again with it, and
    /// what is in `keep` follows its text ([`Kept`]). None if `id` waits in no field of this.
    pub fn came(
        &mut self,
        doc: &mut D,
        id: u64,
        answer: Option<D::Paste>,
        keep: &mut [Kept],
    ) -> Option<Heard> {
        self.answer(doc, id, keep, |op| match op {
            Op::Paste {
                came: came @ Came::Waiting,
                ..
            } => {
                *came = answer.map_or(Came::Nothing, Came::Text);
                true
            }
            Op::Cut {
                taken: taken @ None,
                ..
            } => {
                *taken = Some(answer.is_none());
                true
            }
            _ => false,
        })
    }

    /// The clipboard answered paste `id` with text `size` long, longer than the field holds: it
    /// lands nowhere, as a paste that has no room ([`Self::came`]).
    pub fn too_long(
        &mut self,
        doc: &mut D,
        id: u64,
        size: String,
        keep: &mut [Kept],
    ) -> Option<Heard> {
        self.answer(doc, id, keep, |op| match op {
            Op::Paste {
                came: came @ Came::Waiting,
                ..
            } => {
                *came = Came::TooLong(size);
                true
            }
            _ => false,
        })
    }

    /// The clipboard answered `id`, which `answer` takes into its step, unless it was answered
    /// already: the field does every step again with it ([`Self::came`]).
    fn answer(
        &mut self,
        doc: &mut D,
        id: u64,
        keep: &mut [Kept],
        answer: impl FnOnce(&mut Op<D::Paste>) -> bool,
    ) -> Option<Heard> {
        let log = self.log.as_deref_mut()?;
        let step = log.steps.iter_mut().find(|step| step.id() == Some(id))?;
        if !answer(&mut step.op) {
            return Some(Heard::default());
        }
        let heard = log.redo(doc, keep, Some(id));
        if !log.waits() {
            self.log = None;
        }
        Some(heard)
    }

    /// Leaves the edits already made, but rolls back clipboard operations still waiting.
    pub fn cancel(&mut self, doc: &mut D) {
        let Some(mut log) = self.log.take() else { return };
        for step in &mut log.steps {
            match &mut step.op {
                Op::Paste { id, came: came @ Came::Waiting } => {
                    crate::clipboard::forget(*id);
                    *came = Came::Nothing;
                }
                Op::Cut { taken: taken @ None, .. } => *taken = Some(false),
                _ => {}
            }
        }
        log.redo(doc, &mut [], None);
    }

    /// Whether `id` is a paste or a Cut of this field that the clipboard may still answer.
    pub fn holds(&self, id: u64) -> bool {
        self.log
            .as_ref()
            .is_some_and(|log| log.steps.iter().any(|step| step.id() == Some(id)))
    }

    /// Whether `id` is a paste or a Cut of this field that still waits for the clipboard.
    pub fn awaits(&self, id: u64) -> bool {
        self.log.as_ref().is_some_and(|log| {
            log.steps
                .iter()
                .any(|step| step.id() == Some(id) && step.waits())
        })
    }

    /// Whether nothing waits for the clipboard, which may change the field.
    pub fn is_empty(&self) -> bool {
        self.log.is_none()
    }

    /// Whether a paste waits for the clipboard, besides Cuts.
    pub fn pasting(&self) -> bool {
        self.log.as_ref().is_some_and(|log| {
            log.steps.iter().any(|step| {
                matches!(
                    step.op,
                    Op::Paste {
                        came: Came::Waiting,
                        ..
                    }
                )
            })
        })
    }
}

/// `range` of `text`, in UTF-16 units, as bytes: a place inside a character goes to its end.
pub(crate) fn utf16_bytes(text: &str, range: Range<usize>) -> Range<usize> {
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

/// What a field of one line takes of a paste: its first line, at most [`LINE_BYTES`] of it.
pub(crate) fn one_line(text: &str) -> &str {
    limit_line(text.lines().next().unwrap_or_default())
}

/// The line of a paste that has already turned its CRLFs into LFs. A remaining CR is literal.
pub(crate) fn normalized_line(text: &str) -> &str {
    limit_line(text).split('\n').next().unwrap_or_default()
}

fn limit_line(line: &str) -> &str {
    let mut end = line.len().min(LINE_BYTES);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    &line[..end]
}

/// What a field of one line takes of a paste that starts with `bytes`, which may run on past them:
/// its first line, without the `\r` of a `\r\n` that ends it, at most [`LINE_BYTES`] of it, cut on
/// a character, as far as it is UTF-8.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn line_head(bytes: &[u8]) -> String {
    let line = bytes
        .split(|&byte| byte == b'\n')
        .next()
        .unwrap_or_default();
    let line = match line.strip_suffix(b"\r") {
        Some(ended) if line.len() < bytes.len() => ended,
        _ => line,
    };
    let line = &line[..line.len().min(LINE_BYTES)];
    let text = match std::str::from_utf8(line) {
        Ok(text) => text,
        Err(error) => std::str::from_utf8(&line[..error.valid_up_to()]).unwrap_or_default(),
    };
    one_line(text).to_owned()
}

/// A letter, a digit, or `_`, with what combines with it: what Ctrl+Left and Ctrl+Right take a
/// word to be made of.
fn is_word(character: &str) -> bool {
    character
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// The start of the word before `at`, past what is not a word between them.
fn word_start(text: &str, at: usize) -> usize {
    let (mut start, mut seen) = (at, false);
    for (index, character) in text[..at].grapheme_indices(true).rev() {
        if is_word(character) {
            seen = true;
        } else if seen {
            break;
        }
        start = index;
    }
    start
}

/// The end of the word after `at`, past what is not a word between them.
fn word_end(text: &str, at: usize) -> usize {
    let (mut end, mut seen) = (at, false);
    for (index, character) in text[at..].grapheme_indices(true) {
        if is_word(character) {
            seen = true;
        } else if seen {
            break;
        }
        end = at + index + character.len();
    }
    end
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |index| index + 1)
}

/// Where the line that `at` is on ends: before its line break, `\n` or `\r\n`.
fn line_end(text: &str, at: usize) -> usize {
    match text[at..].find('\n') {
        Some(index) if text[..at + index].ends_with('\r') => at + index - 1,
        Some(index) => at + index,
        None => text.len(),
    }
}

/// Where the character before `at` starts, as a reader sees it, an extended grapheme cluster: a
/// letter with the marks that combine with it, a flag, an emoji that joins others, or a line
/// break's `\r\n`.
fn prev_char(text: &str, at: usize) -> usize {
    text[..at]
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(index, _)| index)
}

/// Where the character after `at` ends, as a reader sees it ([`prev_char`]).
fn next_char(text: &str, at: usize) -> usize {
    text[at..]
        .graphemes(true)
        .next()
        .map_or(at, |character| at + character.len())
}

/// `at`, or its line's end if it falls between the `\r` and the `\n` of a line break.
fn snap(text: &str, at: usize) -> usize {
    if text[..at].ends_with('\r') && text[at..].starts_with('\n') {
        at - 1
    } else {
        at
    }
}

/// `range`, with each end that falls between the `\r` and the `\n` of a line break at its line's
/// end.
pub(crate) fn snap_range(text: &str, range: &Range<usize>) -> Range<usize> {
    snap(text, range.start)..snap(text, range.end)
}

/// `at`, once an edit may have made what is on either side of it one character as a reader sees
/// it: inside a `\r\n`, at its line's end, as [`snap`] puts it; inside any other, after it, as
/// when a letter goes before the marks that combine with it, so that the caret stays after what
/// was typed.
fn joined(text: &str, at: usize) -> usize {
    let at = snap(text, at);
    let mut cursor = GraphemeCursor::new(at, text.len(), true);
    if cursor.is_boundary(text, 0).unwrap_or(true) {
        return at;
    }
    cursor
        .next_boundary(text, 0)
        .ok()
        .flatten()
        .unwrap_or(text.len())
}

/// Where the `chars`th character before `at`, a place between characters as a reader sees them,
/// starts, or the text's start: past the end of the character as a reader sees it that that
/// falls inside of, so that no part of one shows without the rest; or where that starts, if it
/// alone has more characters than the field shows and ends at `at`, so that it shows whole, not
/// at all.
fn back(text: &str, at: usize, chars: usize) -> usize {
    let start = text[..at]
        .char_indices()
        .rev()
        .nth(chars - 1)
        .map_or(0, |(index, _)| index);
    let past = whole_char(text, start, false);
    if past < at || start == at {
        past
    } else {
        whole_char(text, start, true)
    }
}

/// `at`, or, if it falls inside a character as a reader sees it, where that starts if `back`, or
/// else where it ends.
pub(crate) fn whole_char(text: &str, at: usize, back: bool) -> usize {
    let mut cursor = GraphemeCursor::new(at, text.len(), true);
    if cursor.is_boundary(text, 0).unwrap_or(true) {
        return at;
    }
    let next = if back {
        cursor.prev_boundary(text, 0)
    } else {
        cursor.next_boundary(text, 0)
    };
    next.ok()
        .flatten()
        .unwrap_or(if back { 0 } else { text.len() })
}

/// Whether the platform committing `text` over `range` of a field, in UTF-16 units, if it names
/// one, deletes nothing: an input method that stops composing commits nothing over no range, as
/// Windows' Japanese one does as it cancels, and the field and what it selects stay as they were.
/// Nothing committed over a range that the platform names deletes that range.
fn cancels(range: Option<&Range<usize>>, text: &str) -> bool {
    range.is_none() && text.is_empty()
}

/// Whether what the platform commits while `modifiers` are down is what a dead key composed, which
/// the key of a chord ended, Ctrl+X say: X11 commits it as the chord's key comes, before that key
/// reaches the field, where it would replace what the chord is for. It commits nothing: the
/// composition ends, and the field, and what it selects, stay for the chord. Ctrl with Alt is
/// AltGr on Windows, which types.
pub(crate) fn chorded(modifiers: gpui::Modifiers) -> bool {
    (modifiers.control || modifiers.platform) && !modifiers.alt
}

/// How wide the caret is.
pub(crate) const CARET: f32 = 2.;

/// What an input method composes in a field: `text`, in place of `at`, which it replaces only once
/// it commits, with the caret `caret` bytes into it.
pub(crate) struct Composing<'a> {
    pub text: &'a str,
    pub at: Range<usize>,
    pub caret: usize,
}

/// What an input method composes in the field that has the keys: `text`, in place of `at` of the
/// field's text, which it replaces only once it commits. Until then the field, and what it
/// selects, stay as they were: so each field that types keeps its own, whatever the field.
#[derive(Debug, Default)]
pub(crate) struct Composition {
    text: String,
    at: Range<usize>,
    /// The bytes it still replaces after an answer under it ([`Kept`]).
    places: Option<Places>,
    /// Where the input method has the caret, or a selection, in what it composes, in UTF-16 units
    /// from its start: at its end if it says nothing.
    selection: Option<Range<usize>>,
    /// Whether it goes in place of what the field selects, as it does unless the platform named
    /// a range for it: so it follows the selection as a paste lands under it, and otherwise the
    /// bytes that it replaces.
    selected: bool,
    secret: bool,
}

impl Drop for Composition {
    fn drop(&mut self) {
        if self.secret {
            Secret::wipe_string(&mut self.text);
        }
    }
}

/// What the platform committing text does to a field ([`Composition::commit`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Commit {
    /// It types this over these bytes of the field, if it names them, which are those that what
    /// was composed replaces, as they were, once a paste landed under it ([`Kept`]), or else over
    /// what the field selects.
    Type(Option<Kept>, String),
    /// It types nothing: whether what shows changed, as what was composed went.
    Kept(bool),
}

impl Composition {
    pub fn secret() -> Self {
        let mut composition = Self::default();
        composition.secret = true;
        composition
    }

    pub fn units(&self, input: &TextInput) -> usize {
        if self.text.is_empty() {
            return input.text().encode_utf16().count();
        }
        input.text()[..self.at.start].encode_utf16().count()
            + self.text.encode_utf16().count()
            + input.text()[self.at.end..].encode_utf16().count()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// What is composed.
    #[cfg(all(test, target_os = "linux"))]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// `input`'s text as the platform sees it, with what is composed in place of what it replaces
    /// once it commits.
    pub fn visible<'a>(&self, input: &'a TextInput) -> Cow<'a, str> {
        let text = input.text();
        if self.text.is_empty() {
            return Cow::Borrowed(text);
        }
        let at = &self.at;
        Cow::Owned([&text[..at.start], &self.text, &text[at.end..]].concat())
    }

    fn with_visible<T>(&self, input: &TextInput, f: impl FnOnce(&str) -> T) -> T {
        match self.visible(input) {
            Cow::Owned(text) if self.secret => f(Secret::new(text).as_str()),
            text => f(&text),
        }
    }

    /// Where what is composed is in [`Self::visible`], in UTF-16 units: none while nothing is.
    pub fn range(&self, input: &TextInput) -> Option<Range<usize>> {
        if self.text.is_empty() {
            return None;
        }
        let start = input.text()[..self.at.start].encode_utf16().count();
        Some(start..start + self.text.encode_utf16().count())
    }

    /// Where the input method has its caret, or the selection it makes, in [`Self::visible`], in
    /// UTF-16 units, while it composes: by default at the end of what it composes.
    pub fn selected(&self, input: &TextInput) -> Option<Range<usize>> {
        let composed = self.range(input)?;
        Some(
            self.selection
                .as_ref()
                .map_or(composed.end..composed.end, |selected| {
                    composed.start + selected.start..composed.start + selected.end
                }),
        )
    }

    /// What shows of what is composed, if anything ([`render`]).
    pub fn composing(&self) -> Option<Composing<'_>> {
        if self.text.is_empty() {
            return None;
        }
        let caret = self.selection.as_ref().map_or(self.text.len(), |at| {
            utf16_bytes(&self.text, at.end..at.end).end
        });
        Some(Composing {
            text: &self.text,
            at: self.at.clone(),
            caret,
        })
    }

    /// What the input method composes now in `input`: `text`, in place of `range` of
    /// [`Self::visible`], in UTF-16 units, if it names one ([`Self::recompose`]), counted from the
    /// start of what is composed if `relative`, as AppKit counts it, else from the field's start;
    /// or else of what it composed in place of before, or of what is selected; with its caret, or
    /// a selection, at `selected` of `text`, in UTF-16 units from its start, or at its end. It
    /// replaces that only once it commits ([`Self::commit`]): composing nothing, or
    /// [`Self::unmark`], shows the field again as it was, selection and all. Returns whether what
    /// shows changed.
    pub fn mark(
        &mut self,
        input: &TextInput,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        relative: bool,
    ) -> bool {
        let range = match (range, self.range(input)) {
            (Some(range), Some(composed)) if relative => {
                Some(composed.start + range.start..composed.start + range.end)
            }
            (range, _) => range,
        };
        let (at, mut composed, before, over) = match range {
            Some(range) => {
                let (at, composed, before) = self.recompose(input, range, text);
                // Named over what it composed over what was selected, it still is.
                let over = self.selected && !self.text.is_empty() && at == self.at;
                (at, composed, before, over)
            }
            None if !self.text.is_empty() => {
                (self.at.clone(), Cow::Borrowed(text), 0, self.selected)
            }
            None => (input.selection(), Cow::Borrowed(text), 0, true),
        };
        if composed.is_empty() {
            return self.unmark();
        }
        let units = composed.encode_utf16().count();
        // Around what it keeps composed, the caret goes at the end of `text` unless it says.
        let end = text.encode_utf16().count();
        let selection = selected
            .or_else(|| (composed.len() != text.len()).then_some(end..end))
            .map(|at| {
                let start = (before + at.start).min(units);
                start..(before + at.end).clamp(start, units)
            });
        if self.text == composed
            && self.at == at
            && self.selection == selection
            && self.selected == over
        {
            if self.secret && let Cow::Owned(text) = &mut composed {
                Secret::wipe_string(text);
            }
            return false;
        }
        // Widened over more of the field, it still holds on to the bytes it held on to, and to
        // those it covers besides ([`Kept`]); gone elsewhere, to none yet.
        if !(at.start <= self.at.start && self.at.end <= at.end) {
            self.places = None;
        }
        if self.secret && self.text.capacity() < composed.len() {
            Secret::wipe_string(&mut self.text);
        }
        self.text.clear();
        self.text.push_str(&composed);
        if self.secret && let Cow::Owned(text) = &mut composed {
            Secret::wipe_string(text);
        }
        (self.at, self.selection, self.selected) = (at, selection, over);
        true
    }

    /// `text` composed over `range` of [`Self::visible`], in UTF-16 units: what it goes in place
    /// of in the field once it commits, what the input method then composes, and how many UTF-16
    /// units of that come before `text`. Over or next to what it composes already, as Windows' and
    /// macOS' input methods name part of it, what it leaves of that stays composed around `text`.
    fn recompose<'a>(
        &self,
        input: &TextInput,
        range: Range<usize>,
        text: &'a str,
    ) -> (Range<usize>, Cow<'a, str>, usize) {
        let at = self.field_range(input, range.clone());
        let start = self.at.start;
        let end = start + self.text.len();
        let bytes = self.with_visible(input, |visible| utf16_bytes(visible, range));
        if self.text.is_empty() || bytes.end < start || end < bytes.start {
            return (at, Cow::Borrowed(text), 0);
        }
        let before = &self.text[..bytes.start.saturating_sub(start)];
        let after = &self.text[bytes.end.min(end) - start..];
        (
            at.start.min(self.at.start)..at.end.max(self.at.end),
            Cow::Owned([before, text, after].concat()),
            before.encode_utf16().count(),
        )
    }

    /// The input method stopped composing without committing what it composed, which goes: the
    /// field shows as it was. Returns whether what shows changed.
    pub fn unmark(&mut self) -> bool {
        (self.selection, self.places) = (None, None);
        let changed = !self.text.is_empty();
        if self.secret {
            Secret::wipe_string(&mut self.text);
        } else {
            self.text = String::new();
        }
        changed
    }

    /// The input method stopped composing, and what it composed stays, as AppKit's `unmarkText`
    /// has it: it goes into `input` in place of what it replaces.
    pub fn accept(&mut self, input: &TextInput) -> Commit {
        if self.text.is_empty() {
            return Commit::Kept(false);
        }
        let text = self.text.clone();
        self.commit(input, None, &text)
    }

    /// Keeps the composition if the field cannot accept it.
    pub fn try_accept(&mut self, apply: impl FnOnce(Option<Kept>, &str) -> bool) -> bool {
        if !self.text.is_empty()
            && !self.text.chars().any(char::is_control)
            && !apply(self.held(), &self.text)
        {
            return false;
        }
        self.unmark();
        true
    }

    /// Text the platform commits to `input` over `range` of [`Self::visible`], in UTF-16 units, or
    /// else over what an input method composed, in place of what it replaces, or over what is
    /// selected. Over some of what it composed, or next to it, all of it commits, with `text` over
    /// that part, in place of what it replaces: over what is selected, if it went over that and
    /// the range is all inside it, so that it follows the selection as a paste lands under it.
    /// Nothing committed over no range deletes nothing, as Windows' Japanese input method commits
    /// as it cancels; nor does nothing committed over what an input method composed, or over part
    /// of it, as X11 commits when the window loses the keyboard in the middle of a composition:
    /// either cancels it, and the field, and what it selects, stay as they were. Nothing committed
    /// over a range that the platform names deletes that range. Typing what is selected over it
    /// still goes past it.
    pub fn commit(&mut self, input: &TextInput, range: Option<Range<usize>>, text: &str) -> Commit {
        let Some((target, text)) = self.prepare_commit(input, range, text) else {
            return Commit::Kept(self.unmark());
        };
        let target = target.map(|range| Kept {
            places: if self.covers_mark(&range) { self.places.take() } else { None },
            range,
        });
        self.unmark();
        Commit::Type(target, text.into_owned())
    }

    /// Commits platform text only if the field accepts it, leaving the mark intact on refusal.
    /// None means refused; otherwise reports whether the field needs to redraw.
    pub fn try_commit(
        &mut self,
        input: &mut TextInput,
        range: Option<Range<usize>>,
        text: &str,
        apply: impl FnOnce(&mut TextInput, Option<Kept>, &str) -> bool,
    ) -> Option<bool> {
        let Some((target, mut text)) = self.prepare_commit(input, range, text) else {
            return Some(self.unmark());
        };
        let target = target.map(|range| Kept {
            places: if self.covers_mark(&range) { self.places.clone() } else { None },
            range,
        });
        let applied = apply(input, target, &text);
        if self.secret && let Cow::Owned(text) = &mut text {
            Secret::wipe_string(text);
        }
        if !applied {
            return None;
        }
        self.unmark();
        Some(true)
    }

    fn covers_mark(&self, range: &Range<usize>) -> bool {
        range.start <= self.at.start && self.at.end <= range.end
    }

    fn prepare_commit<'a>(
        &self,
        input: &TextInput,
        range: Option<Range<usize>>,
        text: &'a str,
    ) -> Option<(Option<Range<usize>>, Cow<'a, str>)> {
        let composed = self.range(input);
        let cancel = cancels(range.as_ref(), text)
            || (text.is_empty()
                && composed.as_ref().is_some_and(|composed| {
                    range.as_ref().is_none_or(|range| {
                        composed.start <= range.start && range.end <= composed.end
                    })
                }));
        let (target, mut text) = match (&range, &composed) {
            (Some(range), Some(composed))
                if range.start <= composed.end && composed.start <= range.end =>
            {
                let whole = range.start.min(composed.start)..range.end.max(composed.end);
                let text = self.with_visible(input, |visible| {
                    let [around, over] =
                        [whole.clone(), range.clone()].map(|units| utf16_bytes(visible, units));
                    [&visible[around.start..over.start], text, &visible[over.end..around.end]].concat()
                });
                let inside = composed.start <= range.start && range.end <= composed.end;
                let target = (!(self.selected && inside)).then(|| self.field_range(input, whole));
                (target, Cow::Owned(text))
            }
            (Some(range), _) => (Some(self.field_range(input, range.clone())), Cow::Borrowed(text)),
            // What is composed goes in place of what it replaces: what is selected, unless the
            // platform named it a range of its own.
            (None, Some(_)) if !self.selected => (Some(self.at.clone()), Cow::Borrowed(text)),
            (None, _) => (None, Cow::Borrowed(text)),
        };
        let nothing = target.as_ref().map_or_else(|| input.selection().is_empty(), Range::is_empty);
        if cancel || text.chars().any(char::is_control) || (nothing && text.is_empty()) {
            if self.secret && let Cow::Owned(text) = &mut text {
                Secret::wipe_string(text);
            }
            return None;
        }
        Some((target, text))
    }

    /// `range` of [`Self::visible`], in UTF-16 units, as bytes of `input`, kept out of the inside
    /// of a `\r\n`: what is composed stands for what it replaces once it commits.
    pub fn field_range(&self, input: &TextInput, range: Range<usize>) -> Range<usize> {
        if self.text.is_empty() {
            return input.utf16_range(range);
        }
        let at = &self.at;
        let composed = at.start + self.text.len();
        let back = |place: usize, within: usize| {
            if place <= at.start {
                place
            } else if place < composed {
                within
            } else {
                place - self.text.len() + at.len()
            }
        };
        let bytes = self.with_visible(input, |visible| utf16_bytes(visible, range));
        snap_range(
            input.text(),
            &(back(bytes.start, at.start)..back(bytes.end, at.end)),
        )
    }

    /// The bytes of the field that what is composed replaces, for a change of the field to carry
    /// ([`Waiting::came`]): none while nothing is, or while it goes over what is selected, which
    /// it follows instead ([`Self::moved`]).
    pub fn held(&self) -> Option<Kept> {
        (!self.text.is_empty() && !self.selected).then(|| Kept {
            range: self.at.clone(),
            places: self.places.clone(),
        })
    }

    /// `input` changed under it, as a paste landed: what is composed goes in place of what the
    /// field selects now, if it went over what was selected, else of `kept`, where the bytes it
    /// replaces went ([`Self::held`]). Returns whether it moved, which what shows does with it.
    pub fn moved(&mut self, input: &TextInput, kept: Option<Kept>) -> bool {
        if self.text.is_empty() {
            return false;
        }
        let at = if self.selected {
            input.selection()
        } else if let Some(kept) = kept {
            self.places = kept.places;
            kept.range
        } else {
            return false;
        };
        let moved = at != self.at;
        self.at = at;
        moved
    }
}

/// The field's text as it shows, or `placeholder` while it has none: what shows around the caret,
/// with the selection lit, and the caret where it is while the field has the keys. What an input
/// method is `composing` shows underlined in place of what it replaces once it commits, with the
/// caret in it. Text cut before what shows says so, and how long the text is; text cut after, too.
/// A field of one line shows as much of its line as it is wide, and all of the caret ([`fit`]).
pub(crate) fn render(
    input: &TextInput,
    composing: Option<Composing>,
    focused: bool,
    placeholder: &str,
) -> Div {
    render_field(input, composing, focused, placeholder, false, (1., None))
}

/// A field of several lines on a tile, whose text is `zoom` times as large as at 100%, and there in
/// lines as wide as `room` says.
pub(crate) fn render_zoomed(
    input: &TextInput, composing: Option<Composing>, focused: bool, placeholder: &str, zoom: (f32, Option<f32>),
) -> Div {
    render_field(input, composing, focused, placeholder, false, zoom)
}

pub(crate) fn render_masked(input: &TextInput, composing: Option<Composing>, focused: bool, placeholder: &str) -> Div {
    render_field(input, composing, focused, placeholder, true, (1., None))
}

pub(crate) fn bullets(count: usize) -> String {
    "•".repeat(count)
}

/// What a field shows: its text, what is lit in it, and where the caret is.
struct Displayed {
    text: String,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    caret: usize,
    placeholding: bool,
}

/// Where the chips of a field are on screen, once it has been drawn.
pub(crate) struct Chips {
    shown: Option<Shown>,
    /// Which chip of the whole text each one is, and its bytes in the text that shows.
    places: Vec<(usize, Range<usize>)>,
}

impl Chips {
    /// The chip under `at`.
    pub(crate) fn at(&self, at: Point<Pixels>) -> Option<usize> {
        let index = self.shown.as_ref()?.index(at)?;
        self.places.iter().find(|(_, place)| place.contains(&index)).map(|(chip, _)| *chip)
    }
}

/// A field of several lines whose text has a `mark` for each of `labels`, which shows in its place.
pub(crate) fn render_chips(
    input: &TextInput, composing: Option<Composing>, focused: bool, placeholder: &str, (mark, labels): (char, &[String]),
) -> (Div, Chips) {
    if !focused && input.text.is_empty() && composing.is_none() {
        let text = div().min_w_0().w_full().truncate().text_color(rgb(MUTED)).child(SharedString::from(placeholder));
        let chips = Chips { shown: None, places: Vec::new() };
        return (text, chips);
    }
    let shown = input.shown();
    let first = input.text[..shown.start].matches(mark).count();
    let replaced = composing.as_ref().map_or(0..0, |composing| composing.at.clone());
    let chips: Vec<usize> = input.text[shown.clone()].match_indices(mark).enumerate()
        .filter(|(_, (at, _))| !replaced.contains(&(shown.start + at)))
        .map(|(index, _)| first + index)
        .filter(|index| *index < labels.len())
        .collect();
    let (field, places) = with_chips(
        displayed(input, composing, placeholder, false), mark, chips.iter().map(|index| labels[*index].as_str()),
    );
    // A chip's number is fainter than its name.
    let muted = HighlightStyle { color: Some(rgb(MUTED).into()), ..Default::default() };
    let numbers: Vec<_> = places.iter()
        .filter_map(|place| Some((place.start..place.start + field.text[place.clone()].find(']')? + 1, muted)))
        .collect();
    let highlights = combine_highlights(field.highlights, numbers).collect();
    let text = ZoomText::new(field.text, 1.).highlights(highlights).chips(places.clone()).links(places.clone());
    let chips = Chips { shown: Some(text.shown()), places: chips.into_iter().zip(places).collect() };
    let text = caret(text, focused.then_some(field.caret)).text_color(rgb(if field.placeholding { MUTED } else { INK }));
    (around(input, text, 1.), chips)
}

/// `field` with the next of `labels` in place of each `mark`, and where they are.
fn with_chips<'a>(field: Displayed, mark: char, mut labels: impl Iterator<Item = &'a str>) -> (Displayed, Vec<Range<usize>>) {
    let mut text = String::with_capacity(field.text.len());
    let (mut marks, mut places) = (Vec::new(), Vec::new());
    for (at, ch) in field.text.char_indices() {
        let label = if ch == mark && !field.placeholding { labels.next() } else { None };
        let Some(label) = label else {
            text.push(ch);
            continue;
        };
        let start = text.len();
        text.push_str(label);
        marks.push(at);
        places.push(start..text.len());
    }
    let moved = |at: usize| {
        let before = marks.partition_point(|mark| *mark < at);
        at - before * mark.len_utf8() + places[..before].iter().map(|place| place.len()).sum::<usize>()
    };
    let highlights = field.highlights.into_iter().map(|(at, style)| (moved(at.start)..moved(at.end), style)).collect();
    let caret = moved(field.caret);
    (Displayed { text, highlights, caret, placeholding: field.placeholding }, places)
}

fn displayed(input: &TextInput, composing: Option<Composing>, placeholder: &str, masked: bool) -> Displayed {
    let display_len = |text: &str| if masked { text.chars().count() * '•'.len_utf8() } else { text.len() };
    let shown = input.shown();
    let placeholding = input.text.is_empty() && composing.is_none();
    let mut highlights = Vec::new();
    let (text, caret) = if placeholding {
        (placeholder.to_owned(), 0)
    } else {
        let text = &input.text[shown.clone()];
        match composing {
            None => {
                let selection = input.selection();
                let lit = selection.start.max(shown.start)..selection.end.min(shown.end);
                if !lit.is_empty() {
                    let background = HighlightStyle {
                        background_color: Some(rgb(SELECTED_TEXT).into()),
                        ..Default::default()
                    };
                    highlights.push((
                        display_len(&text[..lit.start - shown.start])..display_len(&text[..lit.end - shown.start]),
                        background,
                    ));
                }
                (
                    if masked { bullets(text.chars().count()) } else { text.to_owned() },
                    display_len(&text[..input.caret - shown.start]),
                )
            }
            Some(Composing {
                text: marked,
                at,
                caret,
            }) => {
                let underline = HighlightStyle {
                    underline: Some(UnderlineStyle {
                        thickness: px(1.),
                        color: Some(rgb(INK).into()),
                        wavy: false,
                    }),
                    ..Default::default()
                };
                // On a character's start, even should a place have gone stale.
                let [start, end] = [at.start, at.end].map(|at| {
                    text.floor_char_boundary(at.clamp(shown.start, shown.end) - shown.start)
                });
                let (marked, caret) = if masked {
                    let start = back(marked, caret, LINE.chars / 2);
                    let rest = &marked[start..];
                    let end = rest.char_indices().nth(LINE.chars).map_or(rest.len(), |(end, _)| end);
                    (&rest[..end], caret - start)
                } else {
                    (marked, caret)
                };
                let left = display_len(&text[..start]);
                let marked_len = display_len(marked);
                highlights.push((left..left + marked_len, underline));
                let display = if masked {
                    bullets((left + marked_len + display_len(&text[end..])) / '•'.len_utf8())
                } else {
                    [&text[..start], marked, &text[end..]].concat()
                };
                (display, left + display_len(&marked[..caret]))
            }
        }
    };
    Displayed { text, highlights, caret, placeholding }
}

fn render_field(
    input: &TextInput,
    composing: Option<Composing>,
    focused: bool,
    placeholder: &str,
    masked: bool,
    (zoom, room): (f32, Option<f32>),
) -> Div {
    let field = displayed(input, composing, placeholder, masked);
    let color = rgb(if field.placeholding { MUTED } else { INK });
    if input.shape.lines == 1 {
        let shown = input.shown();
        return div().w_full().min_w_0().child(Line {
            text: field.text.into(),
            highlights: field.highlights,
            color: color.into(),
            caret: field.caret,
            focused,
            cut: (!field.placeholding).then_some([shown.start > 0, shown.end < input.len()]),
        });
    }
    let text = ZoomText::new(field.text, zoom).highlights(field.highlights);
    let text = match room {
        Some(room) => text.room(room),
        None => text,
    };
    around(input, caret(text, focused.then_some(field.caret)).text_color(color), zoom)
}

/// `text`, which `input` shows, between what says that there is more of it.
fn around(input: &TextInput, text: Div, zoom: f32) -> Div {
    let shown = input.shown();
    let cut = |text: String| div().flex_none().text_color(rgb(MUTED)).child(ZoomText::new(text, zoom));
    div()
        .flex()
        .flex_col()
        .children((shown.start > 0).then(|| cut(format!("… ({})", byte_size(input.len())))))
        .child(text.whitespace_normal())
        .children((shown.end < input.len()).then(|| cut("…".into())))
}

/// How a field of one line shows a line of its text `width` wide in its `room`, with the caret
/// `caret` into the line: how far the line moves left, just so far that all of the caret shows,
/// and not at all while it shows as the line starts; and at which of the field's ends a cut
/// marker `marker` wide shows, in the line's room: where the field's text is `cut` before or after
/// the line, and where the line runs on past what of it shows.
fn fit(width: f32, caret: f32, room: f32, marker: f32, cut: [bool; 2]) -> (f32, [bool; 2]) {
    let mut marked = cut;
    loop {
        let shows = room - marker * marked.iter().filter(|&&marked| marked).count() as f32;
        let shift = (caret + CARET - shows).max(0.);
        // A marker takes room, which can move the line further, and none goes again: this ends
        // by the third time round.
        let now = [marked[0] || shift > 0., marked[1] || shift + shows < width];
        if now == marked {
            return (shift, marked);
        }
        marked = now;
    }
}

/// A field of one line as it shows: `text`, lit as `highlights` say, in `color`, moved left as far
/// as [`fit`] says for the caret, `caret` bytes into it, which shows while the field is
/// `focused`; with a cut marker at each end that the field's text is cut at, before or after
/// `text` as `cut` says, or that the line runs on past. A placeholder, `cut` None, shows from its
/// start, as far as the field is wide.
struct Line {
    text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    color: Hsla,
    caret: usize,
    focused: bool,
    cut: Option<[bool; 2]>,
}

impl Element for Line {
    /// How tall a line of the field's text is.
    type RequestLayoutState = Pixels;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Pixels) {
        // The field's width, and a line's height as GPUI lays out text.
        let text = window.text_style();
        let font_size = text.font_size.to_pixels(window.rem_size());
        let height = window.pixel_snap(
            text.line_height
                .to_pixels(font_size.into(), window.rem_size()),
        );
        let style = Style {
            size: size(relative(1.).into(), height.into()),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), height)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Pixels,
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        height: &mut Pixels,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let height = *height;
        let mut style = window.text_style();
        style.color = self.color;
        let font_size = style.font_size.to_pixels(window.rem_size());
        let mut runs = Vec::new();
        let mut at = 0;
        for (range, highlight) in &self.highlights {
            runs.push(style.to_run(range.start - at));
            runs.push(style.clone().highlight(*highlight).to_run(range.len()));
            at = range.end;
        }
        runs.push(style.to_run(self.text.len() - at));
        runs.retain(|run| run.len > 0);
        style.color = rgb(MUTED).into();
        let marker = [style.to_run("…".len())];
        let system = window.text_system();
        let line = system.shape_line(self.text.clone(), font_size, &runs, None);
        let marker = system.shape_line("…".into(), font_size, &marker, None);
        let caret = line.x_for_index(self.caret);
        let (shift, [before, after]) = self.cut.map_or((0., [false; 2]), |cut| {
            let [width, caret, room, marker] =
                [line.width(), caret, bounds.size.width, marker.width()].map(f32::from);
            fit(width, caret, room, marker, cut)
        });
        let left = bounds.left() + if before { marker.width() } else { px(0.) };
        let right = bounds.right() - if after { marker.width() } else { px(0.) };
        let origin = point(left - px(shift), bounds.top());
        let shows = Bounds::from_corners(point(left, bounds.top()), point(right, bounds.bottom()));
        window.with_content_mask(Some(ContentMask { bounds: shows }), |window| {
            let _ = line.paint_background(origin, height, TextAlign::Left, None, window, cx);
            let _ = line.paint(origin, height, TextAlign::Left, None, window, cx);
            if self.focused {
                let caret = Bounds::new(point(origin.x + caret, origin.y), size(px(CARET), height));
                window.paint_quad(fill(caret, rgb(FOCUS_RING)));
            }
        });
        if before {
            let _ = marker.paint(bounds.origin, height, TextAlign::Left, None, window, cx);
        }
        if after {
            // Right after the line and its caret, or at the field's end if the line runs past it.
            let end = origin.x + line.width().max(caret + px(CARET));
            let at = point(end.min(right), bounds.top());
            let _ = marker.paint(at, height, TextAlign::Left, None, window, cx);
        }
    }
}

/// `text`, with the caret before its byte `at`, if any.
fn caret(text: ZoomText, at: Option<usize>) -> Div {
    let shown = text.shown();
    div()
        .relative()
        .min_w_0()
        .child(text)
        .children(at.map(|at| {
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    if let Some(origin) = shown.position(at) {
                        let caret = size(px(CARET), shown.line_height());
                        window.paint_quad(fill(Bounds::new(origin, caret), rgb(FOCUS_RING)));
                    }
                },
            )
            .absolute()
            .size_full()
        }))
}

#[cfg(test)]
pub(crate) mod test_chords {
    pub(crate) const TEXT_START: &str = if cfg!(target_os = "macos") {
        "cmd-up"
    } else {
        "ctrl-home"
    };
    pub(crate) const TEXT_END: &str = if cfg!(target_os = "macos") {
        "cmd-down"
    } else {
        "ctrl-end"
    };
    pub(crate) const SELECT_TO_START: &str = if cfg!(target_os = "macos") {
        "cmd-shift-up"
    } else {
        "ctrl-shift-home"
    };
    pub(crate) const SELECT_TO_END: &str = if cfg!(target_os = "macos") {
        "cmd-shift-down"
    } else {
        "ctrl-shift-end"
    };
}

#[cfg(test)]
mod tests {
    use super::test_chords::{SELECT_TO_END, SELECT_TO_START, TEXT_END, TEXT_START};
    use super::*;

    #[test]
    fn a_chip_moves_the_caret_and_the_selection_after_it() {
        let field = |text: &str, caret, lit: Range<usize>| Displayed {
            text: text.into(), highlights: vec![(lit, HighlightStyle::default())], caret, placeholding: false,
        };
        // Each mark is 3 bytes, and so is "é#".
        let (shown, places) = with_chips(field("a\u{fffc}b\u{fffc}c", 5, 1..8), '\u{fffc}', ["[1] x", "é#"].into_iter());
        assert_eq!((shown.text.as_str(), shown.caret), ("a[1] xbé#c", 7));
        assert_eq!(places, [1..6, 7..10]);
        assert_eq!(shown.highlights[0].0, 1..10);
        let (shown, places) = with_chips(field("\u{fffc}", 0, 0..3), '\u{fffc}', [].into_iter());
        assert_eq!((shown.text.as_str(), places.len()), ("\u{fffc}", 0), "a mark without a label stays");
    }

    #[test]
    fn the_end_of_a_field_shows_wherever_its_caret_is() {
        let long = "é".repeat(LINES.chars + 5);
        for (text, start, shows) in [
            ("", 0, ""), ("one", 0, "one"), ("one\ntwo", 4, "two"), ("one\n\n", 0, "one"), ("\n", 0, ""), (long.as_str(), 10, &long[10..]),
        ] {
            let mut input = TextInput::new(text.to_owned(), LINES);
            input.place([0, 0]);
            let (at, last) = input.last_line();
            assert_eq!((at, last.text(), last.shown()), (start, shows, 0..shows.len()));
        }
    }

    /// A key as the platform reports it, with the word chords of this platform: `word-` is Ctrl,
    /// or Option on macOS.
    fn stroke(chord: &'static str) -> Keystroke {
        let Some((before, key)) = chord.split_once("word-") else {
            return Keystroke::parse(chord).unwrap();
        };
        let mut stroke = Keystroke::parse(key).unwrap();
        let modifiers = &mut stroke.modifiers;
        modifiers.shift = match before {
            "" => false,
            "shift-" => true,
            _ => panic!("{chord}"),
        };
        if cfg!(target_os = "macos") {
            modifiers.alt = true;
        } else {
            modifiers.control = true;
        }
        stroke
    }

    /// `chords` pressed in `input`, where nothing waits.
    fn press(input: &mut TextInput, chords: &[&'static str]) {
        for chord in chords {
            match input.key(&stroke(chord)).expect(chord) {
                Key::Edit(edit) => {
                    Waiting::default().edit(input, edit);
                }
                key => panic!("{chord}: {key:?}"),
            }
        }
    }

    /// The text with the selection in brackets, or the caret as `|`.
    fn marked(input: &TextInput) -> String {
        let text = input.text();
        let selection = input.selection();
        if selection.is_empty() {
            format!("{}|{}", &text[..input.caret], &text[input.caret..])
        } else {
            format!(
                "{}[{}]{}",
                &text[..selection.start],
                &text[selection.clone()],
                &text[selection.end..]
            )
        }
    }

    /// `text` typed over what is selected, where nothing waits.
    fn type_over(input: &mut TextInput, text: &str) {
        Waiting::default().type_text(input, None, text);
    }

    #[test]
    fn left_and_right_step_over_whole_characters_and_typing_goes_at_the_caret() {
        let mut input = TextInput::new("aé😀z".into(), LINE);
        assert_eq!(marked(&input), "aé😀z|");
        press(&mut input, &["left", "left"]);
        assert_eq!(marked(&input), "aé|😀z");
        press(&mut input, &["left", "left", "left"]);
        assert_eq!(marked(&input), "|aé😀z", "Left stops at the start");
        press(&mut input, &["right", "right"]);
        type_over(&mut input, "✓");
        assert_eq!(marked(&input), "aé✓|😀z");
        press(&mut input, &["delete", "backspace"]);
        assert_eq!(marked(&input), "aé|z");
        press(&mut input, &["end", "right", "delete"]);
        assert_eq!(marked(&input), "aéz|", "Right and Delete stop at the end");
        press(&mut input, &["home"]);
        assert_eq!(input.caret(), 0);
    }

    #[test]
    fn shift_extends_the_selection_and_typing_or_erasing_replaces_it() {
        let mut input = TextInput::new("one two three".into(), LINE);
        press(&mut input, &["shift-left", "shift-left", "shift-word-left"]);
        assert_eq!(marked(&input), "one two [three]");
        assert!(input.reversed());
        assert_eq!(input.selected(), "three");
        type_over(&mut input, "3");
        assert_eq!(marked(&input), "one two 3|");
        press(&mut input, &["shift-home"]);
        assert_eq!(marked(&input), "[one two 3]");
        // Left and Right without Shift go to the selection's start and end.
        press(&mut input, &["right"]);
        assert_eq!(marked(&input), "one two 3|");
        press(&mut input, &["shift-word-left", "left"]);
        assert_eq!(marked(&input), "one two |3");
        press(
            &mut input,
            &["shift-word-left", "shift-word-left", "backspace"],
        );
        assert_eq!(marked(&input), "|3");
        for chord in ["ctrl-a", "cmd-a"] {
            press(&mut input, &["end", chord]);
            assert_eq!(marked(&input), "[3]", "{chord}");
        }
    }

    #[test]
    fn words_are_letters_digits_and_underscores_of_any_script() {
        let mut input = TextInput::new("déjà vu, x_1  — Ωμέγα!".into(), LINE);
        let mut stops = Vec::new();
        while input.caret() > 0 {
            press(&mut input, &["word-left"]);
            stops.push(input.caret());
        }
        let text = input.text().to_owned();
        let starts: Vec<_> = stops.iter().map(|&at| &text[at..]).collect();
        assert_eq!(
            starts,
            ["Ωμέγα!", "x_1  — Ωμέγα!", "vu, x_1  — Ωμέγα!", &text]
        );
        press(&mut input, &["word-right", "word-right"]);
        assert_eq!(&text[..input.caret()], "déjà vu");
        // A word at a time, back and forth.
        press(&mut input, &["word-delete"]);
        assert_eq!(input.text(), "déjà vu  — Ωμέγα!");
        press(&mut input, &["word-backspace"]);
        assert_eq!(marked(&input), "déjà |  — Ωμέγα!");
        press(&mut input, &["end", "word-backspace"]);
        assert_eq!(marked(&input), "déjà   — |");
    }

    #[test]
    fn up_and_down_keep_their_column_across_shorter_lines() {
        let mut input = TextInput::new("first line\nab\n\nlonger line here\nend".into(), LINES);
        press(&mut input, &["up", "home"]);
        for _ in 0.."longer".len() {
            press(&mut input, &["right"]);
        }
        let column = |input: &TextInput| {
            let start = line_start(input.text(), input.caret());
            input.text()[start..input.caret()].to_owned()
        };
        assert_eq!(column(&input), "longer");
        press(&mut input, &["up"]);
        assert_eq!(
            column(&input),
            "",
            "an empty line takes the caret to its start"
        );
        press(&mut input, &["up"]);
        assert_eq!(column(&input), "ab");
        press(&mut input, &["up"]);
        assert_eq!(
            column(&input),
            "first ",
            "the column comes back on a longer line"
        );
        press(&mut input, &["up"]);
        assert_eq!(input.caret(), 0, "Up on the first line goes to the start");
        press(&mut input, &["down", "down", "down"]);
        assert_eq!(column(&input), "longer");
        press(&mut input, &["shift-down"]);
        assert_eq!(input.selected(), " line here\nend");
        press(&mut input, &["down"]);
        assert_eq!(
            input.caret(),
            input.len(),
            "Down on the last line goes to the end"
        );
        // Another key forgets the column.
        press(&mut input, &["up", "home", "right", "down"]);
        assert_eq!(column(&input), "e");
        // Home and End are the line's own; the platform's document chords go to the text's ends.
        press(&mut input, &["up", "home"]);
        assert_eq!(column(&input), "");
        press(&mut input, &["shift-end"]);
        assert_eq!(input.selected(), "longer line here");
        press(&mut input, &[TEXT_START]);
        assert_eq!(input.caret(), 0);
        press(&mut input, &[TEXT_END]);
        assert_eq!(input.caret(), input.len());
    }

    #[test]
    fn a_field_of_one_line_leaves_up_and_down_and_unknown_chords_to_its_owner() {
        let mut input = TextInput::new("query".into(), LINE);
        for chord in [
            "up",
            "down",
            "shift-up",
            "pageup",
            "tab",
            "enter",
            "escape",
            "ctrl-p",
            "ctrl-alt-v",
            "q",
        ] {
            assert_eq!(input.key(&stroke(chord)), None, "{chord}");
        }
        assert_eq!(input.caret(), 5);
        for chord in ["ctrl-v", "cmd-v", "ctrl-shift-v"] {
            assert_eq!(input.key(&stroke(chord)), Some(Key::Paste), "{chord}");
        }
        // Copy and Cut take only what is selected.
        assert_eq!(input.key(&stroke("ctrl-c")), Some(Key::Kept));
        assert_eq!(input.key(&stroke("ctrl-x")), Some(Key::Kept));
        press(&mut input, &["shift-left"]);
        assert_eq!(input.key(&stroke("ctrl-c")), Some(Key::Copy));
        assert_eq!(input.key(&stroke("cmd-x")), Some(Key::Cut));
        // As the review found it (r9 #10): Ctrl+Shift+X cut, and so did Ctrl+Super+X. Only
        // Ctrl+X, or Cmd+X, cuts: one shortcut modifier, alone.
        for chord in [
            "ctrl-shift-x",
            "cmd-shift-x",
            "ctrl-cmd-x",
            "ctrl-cmd-c",
            "ctrl-cmd-v",
            "ctrl-cmd-a",
        ] {
            assert_eq!(input.key(&stroke(chord)), None, "{chord}");
        }
        assert_eq!(marked(&input), "quer[y]");
        // Erasing nothing changes nothing.
        let mut empty = TextInput::new(String::new(), LINE);
        for chord in ["backspace", "delete", "word-backspace", "left", "right"] {
            press(&mut empty, &[chord]);
            assert_eq!(marked(&empty), "|", "{chord}");
        }
    }

    /// As a review of r13 found it: Cmd+Up and Cmd+Down, and with Shift, which go to the text's
    /// start and end on macOS, did nothing in a field of one line, where Up and Down are not the
    /// field's. They are any field's on macOS: `abc`, Cmd+Shift+Up selects all of it. Elsewhere
    /// they are no field's.
    #[test]
    fn cmd_up_and_cmd_down_go_to_the_ends_of_any_field_on_macos() {
        let chords = [
            ("cmd-up", To::Start, false),
            ("cmd-shift-up", To::Start, true),
            ("cmd-down", To::End, false),
            ("cmd-shift-down", To::End, true),
        ];
        for shape in [LINE, LINES] {
            let input = TextInput::new("abc".into(), shape);
            for (chord, to, shift) in chords {
                let stroke = Keystroke::parse(chord).unwrap();
                let key = Some(Key::Edit(Edit::Move(to, shift)));
                assert_eq!(input.key_on(&stroke, true), key, "{chord} {shape:?}");
                assert_eq!(input.key_on(&stroke, false), None, "{chord} {shape:?}");
            }
        }
        let mut input = TextInput::new("abc".into(), LINE);
        for (chord, ends) in [
            ("cmd-shift-up", "[abc]"),
            ("cmd-down", "abc|"),
            ("cmd-up", "|abc"),
            ("cmd-shift-down", "[abc]"),
        ] {
            let Some(Key::Edit(edit)) = input.key_on(&Keystroke::parse(chord).unwrap(), true)
            else {
                panic!("{chord}");
            };
            Waiting::default().edit(&mut input, edit);
            assert_eq!(marked(&input), ends, "{chord}");
        }
    }

    /// As the review found it (r10): Backspace after `e` and a combining acute, which show as one
    /// `é`, left a bare `e`. The keys step over, select and erase what shows as one character, an
    /// extended grapheme cluster, whole: a letter with the marks that combine with it, a flag of
    /// two regional indicators, and emoji that zero-width joiners make one; words keep their
    /// marks, and Up and Down keep their column in characters as they show.
    #[test]
    fn keys_step_over_select_and_erase_what_shows_as_one_character_whole() {
        let acute = "e\u{301}";
        let mut input = TextInput::new(format!("a{acute}"), LINE);
        press(&mut input, &["backspace"]);
        assert_eq!(marked(&input), "a|");
        let mut input = TextInput::new(format!("{acute}x"), LINE);
        press(&mut input, &["home", "delete"]);
        assert_eq!(marked(&input), "|x");
        press(&mut input, &["left", "shift-right"]);
        assert_eq!(input.selected(), "x");

        let (us, fr) = ("🇺🇸", "🇫🇷");
        let family = "👩\u{200d}👩\u{200d}👧";
        let mut input = TextInput::new(format!("{us}{fr}{family}"), LINE);
        press(&mut input, &["left"]);
        assert_eq!(input.caret(), us.len() + fr.len(), "the family is one");
        press(&mut input, &["left"]);
        assert_eq!(input.caret(), us.len(), "a flag is two indicators");
        press(&mut input, &["shift-right", "shift-right"]);
        assert_eq!(input.selected(), format!("{fr}{family}"));
        press(&mut input, &["home", "delete"]);
        assert_eq!(input.text(), format!("{fr}{family}"));
        press(&mut input, &["end", "backspace"]);
        assert_eq!(input.text(), fr);

        let mut input = TextInput::new(format!("caf{acute} x"), LINE);
        press(&mut input, &["home", "word-right"]);
        assert_eq!(
            input.caret(),
            format!("caf{acute}").len(),
            "a word keeps its marks"
        );
        press(&mut input, &["word-left"]);
        assert_eq!(input.caret(), 0);

        let mut input = TextInput::new(format!("{acute}{acute}b\nxyz"), LINES);
        press(&mut input, &["home", "right", "right", "up"]);
        assert_eq!(input.caret(), 2 * acute.len(), "two characters in");
        press(&mut input, &["down"]);
        assert_eq!(marked(&input), format!("{acute}{acute}b\nxy|z"));

        // As a review of r11 found it: Delete of the line break between `e` and a combining acute
        // made them one `é`, but left the caret between them, and Backspace took the `e` alone.
        // An edit that joins a letter and its marks leaves the caret after them, as typing a
        // letter before its marks does.
        let mut input = TextInput::new(format!("e\n{}", '\u{301}'), LINES);
        press(&mut input, &["up", "end", "delete"]);
        assert_eq!(marked(&input), format!("{acute}|"));
        press(&mut input, &["backspace"]);
        assert_eq!(marked(&input), "|");
        let mut typist = Typist::new("\u{301}", LINE);
        typist.keys(&["home"]);
        typist.type_in("e");
        typist.type_in("x");
        assert_eq!(typist.marked(), format!("{acute}x|"));
    }

    #[test]
    fn a_field_of_one_line_takes_a_pastes_first_line_cut_on_a_character() {
        assert_eq!(TextInput::new(String::new(), LINE).fit("a\nb"), "a");
        assert_eq!(TextInput::new(String::new(), LINES).fit("a\r\nb"), "a\r\nb");
        assert_eq!(one_line("first\r\nsecond"), "first");
        assert_eq!(one_line("\nsecond"), "");
        let long = "é".repeat(LINE_BYTES);
        let line = one_line(&long);
        assert_eq!(
            (line.len(), line.chars().all(|c| c == 'é')),
            (LINE_BYTES, true)
        );
        let odd = format!("a{long}");
        assert_eq!(one_line(&odd).len(), LINE_BYTES - 1);
        // A paste too long to read whole brings what a field of one line takes from its start.
        let huge = [&b"short\n"[..], &[b'x'; 1 << 20]].concat();
        assert_eq!(line_head(&huge), "short");
        // A paste's line break is `\r\n` as often as `\n`; a `\r` on its own breaks no line.
        assert_eq!(line_head(b"first\r\nsecond"), "first");
        assert_eq!(line_head(b"one\rX\ntwo"), "one\rX");
        assert_eq!(line_head(b"cut short\r"), "cut short\r");
        assert_eq!(line_head(odd.as_bytes()), one_line(&odd));
        assert_eq!(
            line_head(&odd.as_bytes()[..10]),
            "aéééé",
            "cut inside a character"
        );
    }

    #[test]
    fn a_long_text_shows_around_its_caret_as_it_moves_and_changes() {
        let text: String = (0..40).map(|n| format!("line {n:02}\n")).collect();
        let mut input = TextInput::new(text + "end", LINES);
        // At the end, its last lines show, as a long note's tail did.
        let shown = |input: &TextInput| input.text()[input.shown()].to_owned();
        assert_eq!(
            shown(&input),
            "line 35\nline 36\nline 37\nline 38\nline 39\nend"
        );
        // Up keeps what shows until the caret passes its first line, then follows it a line at a
        // time.
        for _ in 0..5 {
            press(&mut input, &["up"]);
        }
        assert!(shown(&input).starts_with("line 35"));
        press(&mut input, &["up"]);
        assert!(shown(&input).starts_with("line 34\n"));
        assert!(input.shown().contains(&input.caret()));
        // Ctrl+Home, or Cmd+Up on macOS, shows the start, and an edit before what shows brings
        // it back from its line.
        press(&mut input, &[TEXT_START]);
        assert_eq!(input.shown().start, 0);
        assert!(shown(&input).ends_with("line 05"));
        press(
            &mut input,
            &["down", "down", "down", "down", "down", "down", "down"],
        );
        assert!(shown(&input).starts_with("line 02\n"));
        Waiting::default().type_text(&mut input, Some(Kept::new(0..0)), "x");
        assert!(shown(&input).starts_with("xline 00\n"));
        // One long line shows as many characters, with the caret in them.
        let mut long = TextInput::new("ab".repeat(500), LINES);
        assert_eq!(long.shown(), 680..1000);
        for _ in 0..600 {
            press(&mut long, &["left"]);
        }
        let shown = long.shown();
        assert!(shown.contains(&long.caret()) && shown.end - shown.start <= 320);
        // A field of one line shows a line's worth of characters, with the caret in them.
        let mut line = TextInput::new("q".repeat(100), LINE);
        assert_eq!(line.shown(), 52..100);
        press(&mut line, &["home"]);
        assert_eq!(line.shown(), 0..48);
        line.set("é".repeat(60));
        assert_eq!(line.shown(), 24..120);
    }

    /// A W's width and the cut marker's, near what they are at 13 px, and the room of Find's field
    /// in a window 320 px wide.
    const W: f32 = 12.;
    const MARKER: f32 = 13.;
    const ROOM: f32 = 252.;

    #[test]
    fn a_line_typed_past_its_fields_end_moves_left_just_so_far_that_its_caret_shows() {
        // As the review found it: 46 Ws, then an X, in Find's field, which showed neither the X
        // nor the caret, past its end.
        let ws = 46. * W;
        let (shift, marked) = fit(ws, ws, ROOM, MARKER, [false; 2]);
        assert_eq!(
            marked,
            [true, false],
            "the Ws' start is cut, and nothing after the caret"
        );
        assert_eq!(
            ws - shift + CARET,
            ROOM - MARKER,
            "the caret ends where the field does"
        );
        let x = ws + 8.;
        let (moved, marked) = fit(x, x, ROOM, MARKER, [false; 2]);
        assert_eq!(marked, [true, false]);
        assert_eq!(
            moved - shift,
            8.,
            "the line moves left by the X, which shows"
        );
        assert_eq!(x - moved + CARET, ROOM - MARKER);
    }

    #[test]
    fn a_line_stays_while_its_caret_shows_and_shows_from_its_start_with_the_caret_there() {
        for caret in [0., 30., 120.] {
            assert_eq!(fit(120., caret, ROOM, MARKER, [false; 2]), (0., [false; 2]));
        }
        // Back at the start of a line past the field's end, or where the caret still shows, the
        // line shows from its start, and a marker says it runs on.
        let line = 47. * W;
        let end = ROOM - MARKER - CARET;
        for caret in [0., end] {
            assert_eq!(
                fit(line, caret, ROOM, MARKER, [false; 2]),
                (0., [false, true])
            );
        }
        // A pixel further, the line's start goes too, which takes the room of a marker.
        assert_eq!(
            fit(line, end + 1., ROOM, MARKER, [false; 2]),
            (1. + MARKER, [true, true])
        );
        // Text cut before the line, by characters, is marked even with nothing of the line cut.
        assert_eq!(
            fit(line, 0., ROOM, MARKER, [true, false]),
            (0., [true, true])
        );
    }

    #[test]
    fn a_cut_marker_shows_at_each_end_that_text_is_cut_at_and_takes_its_room_from_the_line() {
        assert_eq!(
            fit(100., 50., ROOM, MARKER, [true, true]),
            (0., [true, true])
        );
        // The caret in the middle of a long line: both of its ends go, and the caret ends where
        // the room that the markers leave does.
        let (shift, marked) = fit(600., 300., ROOM, MARKER, [false; 2]);
        assert_eq!(marked, [true, true]);
        assert_eq!(300. - shift + CARET, ROOM - 2. * MARKER);
    }

    /// What an input method composes over a place that went stale, inside `é`, shows without
    /// splitting it.
    #[test]
    fn what_is_composed_shows_on_whole_characters_even_over_a_stale_place() {
        let input = TextInput::new("é".into(), LINE);
        let composing = Composing {
            text: "´",
            at: 1..1,
            caret: 2,
        };
        let _ = render(&input, Some(composing), true, "");
    }

    /// A `\r\n` line break, as a note that another client wrote keeps it, is one: End stops before
    /// it, keys step and erase over it whole, Up and Down cross it, and an edit leaves no place
    /// between its two.
    #[test]
    fn a_crlf_line_break_is_one_that_no_key_splits() {
        let mut input = TextInput::new("one\r\ntwo".into(), LINES);
        press(&mut input, &["up", "home", "end"]);
        assert_eq!(input.caret(), 3, "End stops before the line break");
        type_over(&mut input, "!");
        assert_eq!(input.text(), "one!\r\ntwo");
        press(&mut input, &["right"]);
        assert_eq!(input.caret(), 6, "Right steps over it whole");
        press(&mut input, &["left", "shift-right"]);
        assert_eq!(input.selected(), "\r\n", "and Left");
        press(&mut input, &["right", "backspace"]);
        assert_eq!(marked(&input), "one!|two", "Backspace erases it whole");

        let mut input = TextInput::new("ab\r\ncd\r\nef".into(), LINES);
        press(&mut input, &["up", "up"]);
        assert_eq!(input.caret(), 2);
        press(&mut input, &["down"]);
        assert_eq!(input.caret(), 6);
        press(&mut input, &["delete"]);
        assert_eq!(input.text(), "ab\r\ncdef", "Delete erases it whole");
        press(&mut input, &["shift-home"]);
        assert_eq!(input.selected(), "cd");

        let mut input = TextInput::new("a\rX\nb".into(), LINES);
        press(&mut input, &["up", "end", "backspace"]);
        assert_eq!(
            (input.text(), input.caret()),
            ("a\r\nb", 1),
            "an edit that joins `\\r` and `\\n` leaves the caret before them"
        );
    }

    /// A field, and what waits in it, that keys, typing and the clipboard's answers go to as they
    /// do in the viewer's fields.
    struct Typist {
        input: TextInput,
        waiting: Waiting<TextInput>,
    }

    impl Typist {
        fn new(text: &str, shape: Shape) -> Self {
            Self {
                input: TextInput::new(text.into(), shape),
                waiting: Waiting::default(),
            }
        }

        /// What `chord` does: the ID of the paste or Cut it made, if any.
        fn key(&mut self, chord: &'static str) -> Option<u64> {
            match self.input.key(&stroke(chord))? {
                Key::Edit(edit) => {
                    self.waiting.edit(&mut self.input, edit);
                    None
                }
                Key::Paste => Some(self.waiting.paste(&mut self.input)),
                Key::Cut => Some(self.waiting.cut(&mut self.input)),
                Key::Copy | Key::Kept => None,
            }
        }

        fn keys(&mut self, chords: &[&'static str]) {
            for chord in chords {
                self.key(chord);
            }
        }

        fn paste(&mut self) -> u64 {
            self.key("ctrl-v").unwrap()
        }

        fn cut(&mut self) -> u64 {
            self.key("ctrl-x").expect("something is selected")
        }

        fn type_in(&mut self, text: &str) {
            self.waiting.type_text(&mut self.input, None, text);
        }

        /// The clipboard's answer for `id`: a paste's text, or a Cut's text that it refused.
        fn answer(&mut self, id: u64, answer: Option<&str>) -> Option<Heard> {
            let answer = answer.map(str::to_owned);
            self.waiting.came(&mut self.input, id, answer, &mut [])
        }

        fn marked(&self) -> String {
            marked(&self.input)
        }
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

    /// What `play` leaves, with each paste and Cut it made answered as it says, in every order:
    /// the same in each, which it returns.
    fn every_order(play: impl Fn() -> (Typist, Vec<(u64, Option<&'static str>)>)) -> String {
        let mut seen: Option<String> = None;
        let count = play().1.len();
        for order in orders(count) {
            let (mut typist, answers) = play();
            for index in &order {
                let (id, answer) = answers[*index];
                // One that could no longer change the field went already.
                typist.answer(id, answer);
            }
            assert!(typist.waiting.is_empty(), "{order:?}");
            let now = typist.marked();
            match &seen {
                Some(seen) => assert_eq!(&now, seen, "{order:?}"),
                None => seen = Some(now),
            }
        }
        seen.unwrap()
    }

    /// `Team`, `am` selected, Ctrl+V while the clipboard waits, Left, `!`: `!` goes where Left
    /// took the caret from the end of what the paste brought, as it would had the paste landed at
    /// once. Meanwhile the paste shows as nothing over `am`, and what is typed shows around it.
    #[test]
    fn keys_after_a_waiting_paste_do_as_they_would_had_it_landed_at_once() {
        let mut typist = Typist::new("Team", LINE);
        typist.keys(&["shift-left", "shift-left"]);
        let paste = typist.paste();
        assert_eq!(
            typist.marked(),
            "Te|",
            "what the paste replaces goes at once"
        );
        typist.keys(&["left"]);
        typist.type_in("!");
        assert_eq!(typist.marked(), "T!|e");
        let heard = typist.answer(paste, Some("X")).unwrap();
        assert!(heard.changed);
        assert_eq!(typist.marked(), "Te!|X");
        assert!(typist.waiting.is_empty());
        assert!(
            typist.answer(paste, Some("X")).is_none(),
            "it is answered once"
        );
        // A paste that brings nothing leaves what it was asked for over as it was, selected.
        let mut typist = Typist::new("Team", LINE);
        typist.keys(&["shift-left", "shift-left"]);
        let paste = typist.paste();
        typist.answer(paste, None);
        assert_eq!(typist.marked(), "Te[am]");
        // A field of one line takes a paste's first line.
        let mut typist = Typist::new("AB", LINE);
        typist.keys(&["left"]);
        let paste = typist.paste();
        typist.type_in("!");
        typist.answer(paste, Some("X\r\nignored"));
        assert_eq!(typist.marked(), "AX!|B");
    }

    /// As the review found it (r9 #1): an empty field, a paste whose clipboard owner stalls, Ctrl+A
    /// and `X` typed over it. Nothing it brings could change the field, so it waits no more, and
    /// its read of the clipboard stops: a paste after it, from a clipboard that changed meanwhile,
    /// lands, and the stalled one's late answer lands nowhere. So too Ctrl+A and Delete in an
    /// empty switcher, which leaves `j` free to move.
    #[test]
    fn a_paste_that_typing_replaced_whole_waits_no_more_and_its_late_answer_lands_nowhere() {
        let mut typist = Typist::new("", LINE);
        let old = typist.paste();
        typist.keys(&["ctrl-a"]);
        assert!(typist.waiting.pasting(), "Ctrl+A over it may still keep it");
        typist.type_in("X");
        assert!(typist.waiting.is_empty() && !typist.waiting.holds(old));
        let new = typist.paste();
        typist.answer(new, Some("NEW"));
        assert_eq!(typist.marked(), "XNEW|");
        assert!(typist.answer(old, Some("OLD")).is_none());
        assert_eq!(typist.marked(), "XNEW|");

        let mut typist = Typist::new("", LINE);
        typist.paste();
        typist.keys(&["ctrl-a", "delete"]);
        assert!(!typist.waiting.pasting());
        // Erasing what may come before a paste's text keeps it waiting.
        let mut typist = Typist::new("ab", LINES);
        typist.paste();
        typist.keys(&["backspace", "ctrl-a", "right"]);
        typist.type_in("!");
        assert!(typist.waiting.pasting());
    }

    /// As the review found it (r9 #2): `A`, Home, a paste, Ctrl+A, a paste, Left, `!`, then both
    /// pastes answer `P`. The second replaced all of the first, and `!` goes before its `P`, in
    /// either order: `!P`, never `P!P`.
    #[test]
    fn a_paste_over_all_of_an_earlier_one_replaces_it_whichever_answers_first() {
        let end = every_order(|| {
            let mut typist = Typist::new("A", LINES);
            typist.keys(&["home"]);
            let first = typist.paste();
            typist.keys(&["ctrl-a"]);
            let second = typist.paste();
            typist.keys(&["left"]);
            typist.type_in("!");
            (typist, vec![(first, Some("P")), (second, Some("P"))])
        });
        assert_eq!(end, "!|P");
    }

    /// As the review found it (r9 #3, #4, #5, #8): pastes and Cuts over one another, the clipboard
    /// answering in every order. Each ends as it would had each come out at once; a Cut that the
    /// clipboard refused did nothing, and a Ctrl+X over what shows as nothing selected is none.
    #[test]
    fn pastes_and_cuts_over_one_another_end_alike_in_every_order() {
        // #3: `A`, a paste, Ctrl+A, a paste, Ctrl+X: the second paste leaves nothing selected.
        let end = every_order(|| {
            let mut typist = Typist::new("A", LINE);
            let first = typist.paste();
            typist.keys(&["ctrl-a"]);
            let second = typist.paste();
            assert_eq!(typist.key("ctrl-x"), None, "nothing shows selected");
            (typist, vec![(first, Some("P")), (second, Some("P"))])
        });
        assert_eq!(end, "P|");
        // #4: `ABC`, `B` cut, a paste over the rest, which shows as nothing: every Cut refused.
        let end = every_order(|| {
            let mut typist = Typist::new("ABC", LINE);
            typist.keys(&["home", "right", "shift-right"]);
            let cut = typist.cut();
            typist.keys(&["ctrl-a"]);
            let paste = typist.paste();
            typist.keys(&["home", "shift-right"]);
            assert_eq!(typist.key("ctrl-x"), None);
            (typist, vec![(cut, Some("B")), (paste, Some("P"))])
        });
        assert_eq!(end, "[P]");
        // And with something selected for the second Cut: `xy` typed where the paste waits, and
        // `y` cut inside what the paste replaced, refused or taken.
        for (answer, ends) in [(Some("y"), "Px[y]"), (None, "Px|")] {
            let end = every_order(|| {
                let mut typist = Typist::new("ABC", LINE);
                typist.keys(&["home", "right", "shift-right"]);
                let cut = typist.cut();
                typist.keys(&["ctrl-a"]);
                let paste = typist.paste();
                typist.type_in("xy");
                typist.keys(&["shift-left"]);
                assert_eq!(typist.input.selected(), "y");
                let nested = typist.cut();
                assert_eq!(typist.marked(), "x|");
                (
                    typist,
                    vec![(cut, Some("B")), (paste, Some("P")), (nested, answer)],
                )
            });
            assert_eq!(end, ends);
        }
        // #5: a paste over `ABC`, `!` typed on each side of what Left and Right reach, then that
        // cut, and refused.
        let end = every_order(|| {
            let mut typist = Typist::new("ABC", LINE);
            typist.keys(&["ctrl-a"]);
            let paste = typist.paste();
            typist.keys(&["left"]);
            typist.type_in("!");
            typist.keys(&["right"]);
            typist.type_in("!");
            typist.keys(&["shift-left"]);
            let cut = typist.cut();
            (typist, vec![(paste, Some("PQ")), (cut, Some("!"))])
        });
        assert_eq!(end, "P!Q[!]");
        // #8: `A`, Ctrl+A, Ctrl+X, a paste, Ctrl+A; `P`, and the Cut refused: Ctrl+A holds `P`.
        for (cut_answer, ends) in [(Some("A"), "!|"), (None, "!|")] {
            let end = every_order(|| {
                let mut typist = Typist::new("A", LINE);
                typist.keys(&["ctrl-a"]);
                let cut = typist.cut();
                let paste = typist.paste();
                typist.keys(&["ctrl-a"]);
                (typist, vec![(paste, Some("P")), (cut, cut_answer)])
            });
            assert_eq!(end, "[P]");
            let mut typist = Typist::new("A", LINE);
            typist.keys(&["ctrl-a"]);
            let cut = typist.cut();
            let paste = typist.paste();
            typist.keys(&["ctrl-a"]);
            typist.answer(paste, Some("P"));
            typist.answer(cut, cut_answer);
            typist.type_in("!");
            assert_eq!(typist.marked(), ends);
        }
    }

    /// As the review found it (r9 #6, #7): pastes and Cuts by a `\r` and a `\n` that they bring
    /// together or part. None lands inside a line break, none takes a byte it did not select, and
    /// every order ends alike.
    #[test]
    fn pastes_and_cuts_by_a_line_break_keep_its_bytes_in_every_order() {
        // `A\rX\n`: a paste over the LF, `X` cut, then `A` cut, both refused: `A\rXP`.
        let end = every_order(|| {
            let mut typist = Typist::new("A\rX\n", LINES);
            typist.keys(&["up", "end", "shift-right"]);
            assert_eq!(typist.input.selected(), "\n");
            let paste = typist.paste();
            typist.keys(&["shift-left"]);
            let x = typist.cut();
            typist.keys(&["home", "shift-right"]);
            let a = typist.cut();
            (
                typist,
                vec![(paste, Some("P")), (x, Some("X")), (a, Some("A"))],
            )
        });
        assert_eq!(end, "[A]\rXP");
        // `A\rB`: a paste over the CR, then Enter: the CR goes, and the paste's text and the line
        // break stay apart.
        let end = every_order(|| {
            let mut typist = Typist::new("A\rB", LINES);
            typist.keys(&["home", "right", "shift-right"]);
            assert_eq!(typist.input.selected(), "\r");
            let paste = typist.paste();
            typist.type_in("\n");
            (typist, vec![(paste, Some("P"))])
        });
        assert_eq!(end, "AP\n|B");
        // `\rX\n`: the LF selected and cut, and `X` cut, then a paste where they were, both Cuts
        // refused: the CR stays. Once the LF's Cut is refused, Shift+Left selected nothing, so
        // what the second Cut took was never selected: it changes nothing.
        let end = every_order(|| {
            let mut typist = Typist::new("\rX\n", LINES);
            typist.keys(&["up", "end", "shift-right"]);
            let lf = typist.cut();
            typist.keys(&["shift-left"]);
            let x = typist.cut();
            let paste = typist.paste();
            (
                typist,
                vec![(lf, Some("\n")), (x, Some("X")), (paste, Some("P"))],
            )
        });
        assert_eq!(end, "\rXP|\n");
    }

    /// As the review found it (r9 #9): `abc`, a stalled paste over `a`, and a paste of `c` over
    /// `b` that the clipboard answered: its text shows at once, for Copy, Find and the switcher,
    /// though the first still waits.
    #[test]
    fn what_the_clipboard_answered_shows_at_once_though_a_paste_before_it_waits() {
        let mut typist = Typist::new("abc", LINE);
        typist.keys(&["home", "shift-right"]);
        let stalled = typist.paste();
        typist.keys(&["shift-right"]);
        let answered = typist.paste();
        typist.type_in("X");
        assert!(typist.answer(answered, Some("c")).unwrap().changed);
        assert_eq!(typist.marked(), "cX|c");
        typist.keys(&["ctrl-a"]);
        assert_eq!(typist.input.selected(), "cXc");
        typist.answer(stalled, Some("a"));
        assert_eq!(typist.marked(), "[acXc]");
    }

    /// `abc`: `c`, `b` and `a` each cut from the end, the first two refused and the last taken:
    /// `bc` comes back, and only `a`, which went to the clipboard, goes. A Cut never takes text
    /// that it did not put on the clipboard.
    #[test]
    fn a_taken_cut_takes_only_the_text_that_it_put_on_the_clipboard() {
        for order in orders(3) {
            let mut typist = Typist::new("abc", LINES);
            let cuts: Vec<_> = ["c", "b", "a"]
                .into_iter()
                .map(|text| {
                    typist.keys(&["shift-left"]);
                    assert_eq!(typist.input.selected(), text);
                    (typist.cut(), text)
                })
                .collect();
            assert_eq!(typist.marked(), "|");
            for index in &order {
                let (id, text) = cuts[*index];
                let heard = typist.answer(id, (text != "a").then_some(text)).unwrap();
                assert_eq!(heard.back, text != "a");
            }
            assert_eq!(typist.marked(), "|bc", "{order:?}");
        }
    }

    /// A field that holds 8 bytes: a paste with no room lands nowhere, and says how long it was.
    /// While a Cut waits, typing that may not fit is kept, and whether it had room is for the
    /// Cut's answer to settle, as though it had come at once: typed over what the Cut took, it
    /// fits however the clipboard answers; typed beside it, it fits only if the clipboard took the
    /// text, and once the clipboard refuses it, the typing went nowhere, which the answer says.
    #[test]
    fn a_full_field_settles_whether_typing_had_room_once_what_waits_before_it_answers() {
        let full = || Typist {
            input: TextInput::limited("abcdef".into(), LINES, 8),
            waiting: Waiting::default(),
        };
        let mut typist = full();
        let paste = typist.paste();
        let heard = typist.answer(paste, Some("XYZ")).unwrap();
        assert_eq!(
            (heard.changed, heard.refused.as_deref()),
            (false, Some("3 B"))
        );
        assert_eq!(typist.marked(), "abcdef|");
        for refused in [false, true] {
            let mut typist = full();
            typist.keys(&["shift-left", "shift-left", "shift-left"]);
            let cut = typist.cut();
            assert_eq!(typist.marked(), "abc|");
            assert_eq!(
                typist.waiting.type_text(&mut typist.input, None, "!!!"),
                Some(false),
                "kept, though it shows no room while the Cut's text may come back"
            );
            typist.type_in("!!");
            assert_eq!(typist.marked(), "abc!!|");
            let heard = typist.answer(cut, refused.then_some("def")).unwrap();
            assert_eq!(
                (typist.marked().as_str(), heard.full),
                ("abc!!!!!|", false),
                "`!!!` went over what the Cut took, refused: {refused}"
            );

            let mut typist = full();
            typist.keys(&["shift-left", "shift-left", "shift-left"]);
            let cut = typist.cut();
            typist.keys(&["left"]);
            typist.type_in("!!!!!");
            assert_eq!(typist.marked(), "ab|c", "it shows no room yet");
            let heard = typist.answer(cut, refused.then_some("def")).unwrap();
            let ended = if refused { "abc|def" } else { "ab!!!!!|c" };
            assert_eq!(
                (typist.marked().as_str(), heard.full),
                (ended, refused),
                "beside what the Cut took, refused: {refused}"
            );
        }
    }

    /// As the review found it (r10): a field full to the byte, Ctrl+A, a paste of `P`, then `!`.
    /// Answered at once, `P!`; answered after `!`, `!` had found no room, as all that the paste
    /// replaced might come back, and `P` alone. Whether typing has room is for the answers before
    /// it to settle: `P!` either way. Two pastes of a byte each, which both fit once both land,
    /// refuse nothing in either order, though one shows no room while the other waits. Text that
    /// the platform commits over a range it names has room only in place of that range, though
    /// all of the text is selected while a paste waits.
    #[test]
    fn typing_and_pastes_have_room_as_they_would_had_each_answer_come_at_once() {
        let full = || Typist {
            input: TextInput::limited("abcdefgh".into(), LINES, 8),
            waiting: Waiting::default(),
        };
        let mut typist = full();
        typist.keys(&["ctrl-a"]);
        let paste = typist.paste();
        assert_eq!(
            typist.waiting.type_text(&mut typist.input, None, "!"),
            Some(false),
            "kept, though all that the paste replaced may come back"
        );
        let heard = typist.answer(paste, Some("P")).unwrap();
        assert_eq!((heard.refused, heard.full), (None, false));
        assert_eq!(typist.marked(), "P!|");
        let mut typist = full();
        typist.keys(&["ctrl-a"]);
        let paste = typist.paste();
        typist.answer(paste, Some("P"));
        typist.type_in("!");
        assert_eq!(typist.marked(), "P!|", "answered at once");

        for order in orders(2) {
            let mut typist = full();
            typist.keys(&["home", "shift-right", "shift-right"]);
            let first = typist.paste();
            typist.keys(&["end"]);
            let second = typist.paste();
            let pastes = [(first, "P"), (second, "Q")];
            for index in &order {
                let (id, text) = pastes[*index];
                let heard = typist.answer(id, Some(text)).unwrap();
                assert_eq!((heard.refused, heard.full), (None, false), "{order:?}");
            }
            assert_eq!(typist.marked(), "PcdefghQ|", "{order:?}");
        }

        for answer in [None, Some("P")] {
            let mut typist = full();
            typist.keys(&["end"]);
            let paste = typist.paste();
            typist.keys(&["ctrl-a"]);
            assert_eq!(
                typist
                    .waiting
                    .type_text(&mut typist.input, Some(Kept::new(0..1)), "XY"),
                Some(false),
                "`XY` over `a` shows no room"
            );
            assert_eq!(typist.input.text(), "abcdefgh");
            let heard = typist.answer(paste, answer).unwrap();
            assert_eq!(
                (typist.input.text(), heard.full),
                ("abcdefgh", true),
                "{answer:?}"
            );
        }
    }

    /// As a review of r11 found it: a field full to the byte, a paste at its end, Ctrl+A, and a
    /// paste over all of the text, both of `X`. Answered first, the paste over all of it let go
    /// of the one at the end; answered second, the one at the end had already said it had no
    /// room, which takes back a Save. What had no room says so only once no paste over all of
    /// the text that waits after it may go over it: in neither order when that paste brings `X`,
    /// and in both, once, when it brings nothing.
    #[test]
    fn what_had_no_room_says_so_only_once_no_paste_after_it_may_go_over_it() {
        for (over, refused, ends) in [(Some("X"), 0, "X|"), (None, 1, "[abcdefgh]")] {
            for order in orders(2) {
                let mut typist = Typist {
                    input: TextInput::limited("abcdefgh".into(), LINES, 8),
                    waiting: Waiting::default(),
                };
                typist.keys(&["end"]);
                let first = typist.paste();
                typist.keys(&["ctrl-a"]);
                let last = typist.paste();
                let answers = [(first, Some("X")), (last, over)];
                let mut said = Vec::new();
                for index in &order {
                    let (id, text) = answers[*index];
                    said.extend(typist.answer(id, text).and_then(|heard| heard.refused));
                }
                assert_eq!(said.len(), refused, "{over:?} {order:?}");
                assert_eq!(typist.marked(), ends, "{over:?} {order:?}");
            }
        }
    }

    /// Text that the platform commits over a place it names, while a paste waits before it, goes
    /// over the same text once the paste lands. As the review found it (r10): `a|b`, a paste at
    /// the caret, End, and `β` over `b`, which the platform names: the range started after `a`,
    /// so it took the `P` that landed there too, `aβ`. A range goes by the bytes it covers: `aPβ`,
    /// as when the paste lands at once.
    #[test]
    fn typing_at_a_place_the_platform_names_follows_its_text_as_a_paste_lands() {
        let mut typist = Typist::new("ab", LINE);
        typist.keys(&["home"]);
        let paste = typist.paste();
        typist.keys(&["end"]);
        // The platform names `b`, as macOS' accent menu names the character before the caret.
        let at = typist.input.utf16_range(1..2);
        assert_eq!(&typist.input.text()[at.clone()], "b");
        typist
            .waiting
            .type_text(&mut typist.input, Some(Kept::new(at)), "β");
        let mut kept = Kept::new(0..1);
        typist.waiting.came(
            &mut typist.input,
            paste,
            Some("P".into()),
            std::slice::from_mut(&mut kept),
        );
        assert_eq!(typist.marked(), "Paβ|");
        assert_eq!(kept.range, 1..2, "a place kept follows its text");

        for late in [false, true] {
            let mut typist = Typist::new("ab", LINE);
            typist.keys(&["home", "right"]);
            let paste = typist.paste();
            if !late {
                typist.answer(paste, Some("P"));
            }
            typist.keys(&["end"]);
            let at = typist
                .input
                .utf16_range(typist.input.len() - 1..typist.input.len());
            assert_eq!(&typist.input.text()[at.clone()], "b");
            typist
                .waiting
                .type_text(&mut typist.input, Some(Kept::new(at)), "β");
            if late {
                typist.answer(paste, Some("P"));
            }
            assert_eq!(typist.marked(), "aPβ|", "late: {late}");
        }
    }

    /// As the review found it (r10): an empty field of lines, a paste of `AB` whose answer is
    /// late, Home, Ctrl+Shift+Home, Delete and `!`. Home goes to the start of `AB`, Ctrl+Shift+Home
    /// selects nothing, and Delete takes `A`: `!B`. The paste had let go as though nothing it
    /// brought could change the field, as nothing did of the lines ending in a line break that it
    /// was tried with, where Home stays at the end. A paste waits until a step leaves the field
    /// the same however it comes out.
    #[test]
    fn a_paste_waits_until_what_follows_it_leaves_the_field_the_same_whatever_it_brings() {
        let play = || {
            let mut typist = Typist::new("", LINES);
            let paste = typist.paste();
            typist.keys(&["home", SELECT_TO_START, "delete"]);
            assert!(typist.waiting.pasting(), "what it brings may still show");
            typist.type_in("!");
            (typist, vec![(paste, Some("AB"))])
        };
        assert_eq!(every_order(play), "!|B");
        let mut typist = Typist::new("", LINES);
        let paste = typist.paste();
        typist.answer(paste, Some("AB"));
        typist.keys(&["home", SELECT_TO_START, "delete"]);
        typist.type_in("!");
        assert_eq!(typist.marked(), "!|B", "answered at once");
    }

    /// As the review found it (r10, r9 #1): five pastes whose clipboard owner stalls, Ctrl+A and
    /// `X`, then a paste from a new owner, which brought the stalled owner's `OLD`: past four
    /// that wait, the stalled pastes were never let go, so their read went on, and the new paste
    /// shared it. Typing over all of the text leaves it the same however many wait, and whatever
    /// they bring: they wait no more, so their reads stop, and the new paste lands `NEW`.
    #[test]
    fn typing_over_all_of_the_text_lets_go_of_every_paste_that_waits_however_many() {
        for count in [1, 5, 41] {
            let mut typist = Typist::new("", LINE);
            let old: Vec<u64> = (0..count).map(|_| typist.paste()).collect();
            typist.keys(&["ctrl-a"]);
            assert!(
                typist.waiting.pasting(),
                "{count}: Ctrl+A over them may keep them"
            );
            typist.type_in("X");
            assert!(typist.waiting.is_empty(), "{count}");
            assert!(old.iter().all(|&id| !typist.waiting.holds(id)), "{count}");
            let new = typist.paste();
            typist.answer(new, Some("NEW"));
            for id in old {
                assert!(typist.answer(id, Some("OLD")).is_none());
            }
            assert_eq!(typist.marked(), "XNEW|", "{count}");
        }
    }

    /// As a review of r11 found it: in an empty field of one line, a paste whose owner stalls,
    /// Right, Shift+Home and `X`. Right goes nowhere past the end, whatever the paste brings,
    /// but the field lost track of where the caret was, so `X` did not let go of the paste, and
    /// the next paste could share its read. A key that goes on toward the end that the caret is
    /// at leaves it there, and Left without Shift goes to the start of a selection that starts at
    /// the text's start: `X` goes over all of the text, and lets go.
    #[test]
    fn keys_toward_the_end_the_caret_is_at_leave_it_there_as_a_paste_waits() {
        for (shape, keys) in [
            (LINE, &["right", "shift-home"][..]),
            (LINE, &["word-right", "shift-right", "shift-home"]),
            (LINES, &["down", SELECT_TO_START]),
            (LINES, &["end", SELECT_TO_START]),
            (LINES, &["ctrl-a", "left", SELECT_TO_END]),
        ] {
            let mut typist = Typist::new("", shape);
            let old = typist.paste();
            typist.keys(keys);
            typist.type_in("X");
            assert!(
                typist.waiting.is_empty() && !typist.waiting.holds(old),
                "{keys:?}"
            );
            let new = typist.paste();
            typist.answer(new, Some("NEW"));
            assert!(typist.answer(old, Some("OLD")).is_none());
            assert_eq!(typist.marked(), "XNEW|", "{keys:?}");
        }
    }

    /// As the review found it (r10): in a text of 900 KiB, with four pastes stalled, Ctrl+A and a
    /// key held the window's thread 85 ms, as each paste was tried against what the others might
    /// bring, copying the text each time. Typing over all of the text leaves it the same however
    /// they come out, which the field knows at once: well inside a frame, however many wait.
    #[test]
    fn typing_over_all_of_a_long_text_while_pastes_stall_takes_no_time() {
        let budget = std::time::Duration::from_millis(if cfg!(debug_assertions) { 50 } else { 5 });
        let long = "abcdefg\n".repeat(900 * 1024 / 8);
        for count in [4, 5] {
            let mut fastest = std::time::Duration::MAX;
            // A machine that does more at the same time takes the thread away in some tries.
            for _ in 0..20 {
                if fastest < budget {
                    break;
                }
                let mut typist = Typist::new(&long, LINES);
                for _ in 0..count {
                    typist.keys(&["left"]);
                    typist.paste();
                }
                let start = std::time::Instant::now();
                typist.keys(&["ctrl-a"]);
                typist.type_in("!");
                fastest = fastest.min(start.elapsed());
                assert_eq!(typist.marked(), "!|");
                assert!(typist.waiting.is_empty());
            }
            assert!(
                fastest < budget,
                "{count} stalled: {fastest:?}, over {budget:?}"
            );
        }
    }

    /// As a review of r11 found it: `draft`, five pastes at its end whose owner has stopped,
    /// Shift+Left and Backspace, which erase the last character, whichever it is, and so leave the
    /// caret at the end however the pastes come out, then Ctrl+Shift+Home and `X`, which go over
    /// all of the text: the pastes wait no more, and their reads stop, so that a paste from the
    /// clipboard's next owner lands, `XNEW`, and their late answers land nowhere. So too what a
    /// selection from the start erases leaves the caret there, for Ctrl+Shift+End.
    #[test]
    fn erasing_what_is_selected_up_to_an_end_leaves_the_caret_there_whatever_waits() {
        let mut typist = Typist::new("draft", LINES);
        let old: Vec<u64> = (0..5).map(|_| typist.paste()).collect();
        typist.keys(&["shift-left", "backspace", SELECT_TO_START]);
        typist.type_in("X");
        assert!(typist.waiting.is_empty(), "the pastes of OLD wait no more");
        let new = typist.paste();
        typist.answer(new, Some("NEW"));
        for id in old {
            assert!(typist.answer(id, Some("OLD")).is_none());
        }
        assert_eq!(typist.marked(), "XNEW|");

        let mut typist = Typist::new("draft", LINES);
        typist.keys(&[TEXT_START]);
        let old: Vec<u64> = (0..3).map(|_| typist.paste()).collect();
        typist.keys(&[SELECT_TO_START, "backspace", SELECT_TO_END]);
        typist.type_in("X");
        assert!(
            typist.waiting.is_empty(),
            "the pastes at the start wait no more"
        );
        for id in old {
            assert!(typist.answer(id, Some("OLD")).is_none());
        }
        assert_eq!(typist.marked(), "X|");
    }

    /// As a review of r11 found it: a field full to the byte, its first byte selected, a paste of
    /// two bytes over it, Ctrl+Shift+End, which selects all of the text only if that paste has no
    /// room, and a paste over that, both of `XX`. The second goes over all of the text only
    /// because the first had no room, which says so in either order, though both end `XX`: in one
    /// order the first's answer settled that the second went over all of the text before it
    /// came. Where the second goes over all of the text however the first comes out, as after
    /// Shift+Left and Backspace at the end, that the first had no room is no matter, in either
    /// order.
    #[test]
    fn only_a_step_over_all_of_the_text_whatever_came_before_it_makes_what_failed_no_matter() {
        let full = || Typist {
            input: TextInput::limited("x".repeat(8), LINES, 8),
            waiting: Waiting::default(),
        };
        for order in orders(2) {
            let mut typist = full();
            typist.keys(&[TEXT_START, "shift-right"]);
            let first = typist.paste();
            typist.keys(&[SELECT_TO_END]);
            let second = typist.paste();
            let mut refused = Vec::new();
            for index in &order {
                let heard = typist.answer([first, second][*index], Some("XX")).unwrap();
                refused.extend(heard.refused);
            }
            assert_eq!(typist.marked(), "XX|", "{order:?}");
            assert_eq!(refused, ["2 B"], "{order:?}");
        }
        for order in orders(2) {
            let mut typist = full();
            let first = typist.paste();
            typist.keys(&["shift-left", "backspace", SELECT_TO_START]);
            let second = typist.paste();
            for index in &order {
                if let Some(heard) = typist.answer([first, second][*index], Some("X")) {
                    assert_eq!(heard.refused, None, "{order:?}");
                }
            }
            assert_eq!(typist.marked(), "X|", "{order:?}");
            assert!(typist.waiting.is_empty());
        }
    }

    /// As a review of r11 found it: a title of `e` and a combining acute, then 47 `x`, with the
    /// caret at its end, showed from between the `e` and its accent. What shows of a field starts
    /// and ends on characters as a reader sees them.
    #[test]
    fn what_shows_of_a_long_line_starts_and_ends_on_whole_characters() {
        let title = format!("e\u{301}{}", "x".repeat(47));
        let input = TextInput::new(title.clone(), LINE);
        assert_eq!(&title[input.shown()], "x".repeat(47));
        let title = format!("{}e\u{301}y", "x".repeat(47));
        let mut input = TextInput::new(title.clone(), LINE);
        press(&mut input, &["home"]);
        assert_eq!(&title[input.shown()], "x".repeat(47));
        let note = format!("{}\r\nnext", "x".repeat(10));
        let mut input = TextInput::new(
            note.clone(),
            Shape {
                lines: 1,
                chars: 11,
            },
        );
        press(&mut input, &["home"]);
        assert_eq!(
            &note[input.shown()],
            "x".repeat(10),
            "nor between `\\r` and `\\n`"
        );
        // A character as a reader sees it with more characters than the field shows shows whole,
        // wherever the caret is.
        let zalgo = format!("e{}", "\u{301}".repeat(60));
        let mut input = TextInput::new(zalgo.clone(), LINE);
        assert_eq!(&zalgo[input.shown()], zalgo, "with the caret at its end");
        press(&mut input, &["home"]);
        assert_eq!(&zalgo[input.shown()], zalgo, "with the caret at its start");
    }

    /// As a review of r12 found it: a title of `e` and 48 `x`, with the caret at its end, then
    /// Left 48 times, which leaves the caret where what shows starts, after `e`, and a combining
    /// acute typed, or pasted, there. It made one character with `e`, and what shows went on
    /// starting between them, with the accent alone; and so for `ा` in 60 `क`, which showed on a
    /// dotted circle. An edit where what shows starts that makes one character with what comes
    /// before it has what shows start where that does, with the caret in it.
    #[test]
    fn an_edit_where_what_shows_starts_has_it_start_on_a_whole_character() {
        for (text, mark) in [
            (format!("e{}", "x".repeat(48)), "\u{301}"),
            ("क".repeat(60), "\u{93e}"),
        ] {
            for pasted in [false, true] {
                let mut typist = Typist::new(&text, LINE);
                for _ in 0..48 {
                    typist.key("left");
                }
                let caret = typist.input.caret();
                assert_eq!(typist.input.shown().start, caret, "{mark:?}");
                if pasted {
                    let paste = typist.paste();
                    typist.answer(paste, Some(mark));
                } else {
                    typist.type_in(mark);
                }
                let mut edited = text.clone();
                edited.insert_str(caret, mark);
                let input = &typist.input;
                assert_eq!(input.text(), edited, "{mark:?} pasted: {pasted}");
                let shown = input.shown();
                assert!(
                    edited
                        .grapheme_indices(true)
                        .any(|(index, _)| index == shown.start),
                    "{mark:?} pasted: {pasted}: {shown:?}"
                );
                assert!(
                    shown.start < input.caret() && input.caret() <= shown.end,
                    "{mark:?} pasted: {pasted}: the caret shows after what it made"
                );
            }
        }
    }

    /// A tiny random walk, the same every run.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, count: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % count as u64) as usize
        }

        fn pick<T: Copy>(&mut self, from: &[T]) -> T {
            from[self.below(from.len())]
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Act {
        Chord(&'static str),
        Type(&'static str),
        /// Ctrl+V, and what the clipboard answers.
        Paste(Option<&'static str>),
        /// Ctrl+X, and whether the clipboard takes the text.
        Cut(bool),
    }

    /// What a run leaves: the field, what it showed at each Ctrl+X, and what the answers said came
    /// to nothing.
    #[derive(Debug, PartialEq, Eq)]
    struct Ended {
        field: String,
        cuts: Vec<String>,
        said: Vec<String>,
    }

    /// Plays `acts` in `text`, in a field of `shape` that holds `limit` bytes: the clipboard
    /// answers the paste or Cut of act `index` right after act `due[index]` (all acts for
    /// `acts.len()`), and those due together in the order of `rank`.
    fn play(
        (text, shape, limit): (&str, Shape, usize),
        acts: &[Act],
        due: &[usize],
        rank: &[usize],
    ) -> Ended {
        let mut typist = Typist {
            input: TextInput::limited(text.into(), shape, limit),
            waiting: Waiting::default(),
        };
        let mut asked: Vec<(usize, u64, Option<&'static str>)> = Vec::new();
        // What came to nothing, and the size of the last paste that had no room, as an editor
        // says it: what says so says it in the order of the steps.
        let (mut cuts, mut said, mut refused) = (Vec::new(), Vec::new(), None);
        for (index, act) in acts.iter().enumerate() {
            match *act {
                Act::Chord(chord) => typist.keys(&[chord]),
                Act::Type(text) => typist.type_in(text),
                Act::Paste(answer) => asked.push((index, typist.paste(), answer)),
                Act::Cut(taken) => {
                    cuts.push(typist.marked());
                    if let Some(id) = typist.key("ctrl-x") {
                        asked.push((index, id, (!taken).then_some("cut")));
                    }
                }
            }
            for after in [index, acts.len()] {
                if after == acts.len() && index + 1 != acts.len() {
                    continue;
                }
                let mut now: Vec<_> = asked
                    .iter()
                    .filter(|(asked, ..)| due[*asked].min(acts.len()) == after)
                    .copied()
                    .collect();
                now.sort_by_key(|(asked, ..)| rank[*asked]);
                for (_, id, answer) in now {
                    let Some(heard) = typist.answer(id, answer) else {
                        continue;
                    };
                    let kinds = [heard.full, heard.empty, heard.back];
                    refused = heard.refused.or(refused);
                    for (kind, name) in kinds.into_iter().zip(["full", "empty", "back"]) {
                        said.extend(kind.then(|| name.to_owned()));
                    }
                }
            }
        }
        assert!(typist.waiting.is_empty(), "{acts:?} {due:?}");
        said.extend(refused.map(|size| format!("refused {size}")));
        said.sort_unstable();
        said.dedup();
        Ended {
            field: typist.marked(),
            cuts,
            said,
        }
    }

    /// Hundreds of random keys, typing, pastes and Cuts, in random fields, each played with the
    /// clipboard answering at once, then answering in every order once all the keys are in, and at
    /// random times between them. The clipboard answering in any order, after the keys, leaves
    /// the field the same, and says the same came to nothing; and any run that showed at each
    /// Ctrl+X what answering at once showed, which every run without a Cut does, leaves the field
    /// as answering at once did. Some fields hold no more than a few bytes past their text, so
    /// that pastes and typing may have no room.
    #[test]
    fn every_order_and_time_the_clipboard_answers_in_ends_as_answering_at_once() {
        const TEXTS: [&str; 7] = ["", "ab", "a\r\nb", "\rX\n", "A\rB", "x y\nz", "é_1 2"];
        const CHORDS: [&str; 14] = [
            "left",
            "right",
            "home",
            "end",
            "shift-left",
            "shift-right",
            "shift-home",
            "shift-end",
            "ctrl-a",
            "backspace",
            "delete",
            "word-backspace",
            "up",
            "shift-down",
        ];
        const TYPED: [&str; 8] = ["a", "b", "é", "\n", "\r\n", "\r", " ", "xy"];
        const PASTED: [Option<&str>; 7] = [
            Some("P"),
            Some("Q\nR"),
            Some("S\r\nT"),
            Some("\n"),
            Some("\r"),
            Some("uv w"),
            None,
        ];
        let mut dice = Dice(0x5eed_1234_abcd_ef01);
        let (mut compared, mut runs) = (0, 0);
        for run in 0..600 {
            let text = dice.pick(&TEXTS);
            let shape = if dice.below(4) == 0 { LINE } else { LINES };
            // A third of the runs in a field that holds no more than a few bytes past its text.
            let limit = if run % 3 == 2 {
                text.len() + dice.below(5)
            } else {
                usize::MAX
            };
            let field = (text, shape, limit);
            let acts: Vec<Act> = (0..2 + dice.below(10))
                .map(|_| match dice.below(10) {
                    0..=3 => Act::Chord(dice.pick(&CHORDS)),
                    4 | 5 => Act::Type(dice.pick(&TYPED)),
                    6..=8 => Act::Paste(dice.pick(&PASTED)),
                    _ => Act::Cut(dice.below(2) == 0),
                })
                .collect();
            let count = acts.len();
            let ranks: Vec<usize> = (0..count).collect();
            let at_once: Vec<usize> = (0..count).collect();
            let sync = play(field, &acts, &at_once, &ranks);
            let mut check = |ended: Ended, due: &[usize], rank: &[usize]| {
                runs += 1;
                if ended.cuts == sync.cuts {
                    compared += 1;
                    assert_eq!(
                        ended.field, sync.field,
                        "{text:?} {acts:?} {due:?} {rank:?}"
                    );
                }
                ended
            };
            // Every order, once all the keys are in.
            let late = vec![count; count];
            let mut after: Option<Ended> = None;
            let asks: Vec<usize> = (0..count)
                .filter(|&index| matches!(acts[index], Act::Paste(_) | Act::Cut(_)))
                .collect();
            let all = orders(asks.len());
            let step = all.len().div_ceil(24);
            for order in all.iter().step_by(step) {
                let mut rank = vec![0; count];
                for (place, &ask) in order.iter().enumerate() {
                    rank[asks[ask]] = place;
                }
                let ended = check(play(field, &acts, &late, &rank), &late, &rank);
                match &after {
                    Some(after) => assert_eq!(&ended, after, "{text:?} {acts:?} {order:?}"),
                    None => after = Some(ended),
                }
            }
            // At random times.
            for _ in 0..8 {
                let due: Vec<usize> = (0..count)
                    .map(|index| index + dice.below(count - index + 1))
                    .collect();
                let rank: Vec<usize> = (0..count).map(|_| dice.below(count)).collect();
                check(play(field, &acts, &due, &rank), &due, &rank);
            }
        }
        assert!(
            compared * 5 >= runs * 3,
            "{compared} of {runs} runs compared"
        );
    }
}
