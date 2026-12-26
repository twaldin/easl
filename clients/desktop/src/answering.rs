//! The answers that the user composes for open asks, where the keys that compose them go, and
//! what each key does. Nothing here touches the link: the viewer sends an [`Answer`] only when the
//! user confirms a draft, with Enter or the Answer button.

use crate::text_input::{
    self, Commit, Composition, Doc, Edit, Kept, Key, LINES, Paste, TextInput, Waiting,
};
use easl_desktop::{Answer, Ask, TransportError};
use gpui::{KeyDownEvent, Keystroke, Task};
use std::{borrow::Cow, collections::HashMap, ops::Range};

pub(crate) enum Phase {
    /// Being composed, or ready to send again.
    Ready,
    /// Written to the link; the host has not replied.
    Sending,
    /// The host recorded it. The ask leaves with the next snapshot.
    Sent,
    /// What went wrong, for the user. The draft stands, so sending again is a retry.
    Failed(String),
}

/// Which link a snapshot came over, as the viewer counts its links, and which opening of the board
/// it shows on that link ([`easl_desktop::Scene::epoch`]). A later one compares greater.
pub(crate) type View = (u64, u64);

/// Where the user composes an answer. A question can show in both at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Place {
    /// Its row in the drawer.
    #[default]
    Panel,
    /// Its tile on the board.
    Tile,
}

/// How far a key moves a confidence, and what a click on its slider snaps to, in percent.
const SURER: u8 = 10;
const SURE_STEP: f64 = 5.;

/// Why a draft waits for the user to review it before it can be sent. The first Enter, or a click
/// on Keep answer, takes it as the answer to the question as the board shows it now, in the
/// board's opening as it is now, and sends nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Review {
    /// The board shows the question otherwise than when the user answered it: the host changed
    /// it, or the board came back with another question of the same ID, even of the same revision.
    Changed,
    /// The board has been read anew since, over a new link or once the host closed it and opened
    /// it again: an answer goes only to the opening of the board that it was composed in.
    Reread,
    /// The host recorded the answer, and a later link, or a later opening of the board, shows the
    /// ask open without it: the answer never reached this board.
    Unrecorded,
}

impl Review {
    /// What the question says of it.
    pub fn notice(self) -> &'static str {
        match self {
            Self::Changed => "Question changed",
            Self::Reread => "Board reloaded",
            Self::Unrecorded => "Not recorded",
        }
    }
}

/// One ask's answer in progress: the option picked and a note, for the question as the board
/// showed it when the user started it, or last kept it.
pub(crate) struct Draft {
    /// The picked option's ID. An option that has left the ask counts as none.
    pick: Option<String>,
    pub note: Note,
    /// How sure the user is, in percent, once they say.
    confidence: Option<u8>,
    /// The question as the user answered it. A draft whose question the board shows otherwise waits
    /// for the user to review it; one that only moved on the board does not.
    basis: Ask,
    /// The view that showed `basis`: the answer goes in its opening of the board, over its link,
    /// and nowhere else. A draft that a later view shows waits for review.
    view: View,
    /// The host recorded the answer from `view`, and a later view shows the ask open.
    unrecorded: bool,
    /// The view the user dismissed the question in, while that is what is on its way or done.
    dismissed: Option<View>,
    pub phase: Phase,
    /// Waits for the host's reply while the draft is [`Phase::Sending`].
    task: Option<Task<()>>,
}

impl Draft {
    /// A draft that `A` starts, in `view`: the recommended option picked, if the asker named one.
    fn start(ask: &Ask, view: View) -> Self {
        Self {
            pick: ask
                .options
                .iter()
                .find(|option| option.recommended)
                .map(|option| option.id.clone()),
            ..Self::blank(ask, view)
        }
    }

    fn blank(ask: &Ask, view: View) -> Self {
        Self {
            pick: None,
            note: Note::default(),
            confidence: None,
            basis: ask.clone(),
            view,
            unrecorded: false,
            dismissed: None,
            phase: Phase::Ready,
            task: None,
        }
    }

    /// Sending or sent: nothing more can be written to it or sent from it.
    pub fn busy(&self) -> bool {
        matches!(self.phase, Phase::Sending | Phase::Sent)
    }

    /// Whether what is on its way, or done, takes the question back rather than answers it.
    pub fn dismissed(&self) -> bool {
        self.dismissed.is_some()
    }

    /// How sure the user is, in percent, if `ask` wants to know and the user said.
    pub fn confidence(&self, ask: &Ask) -> Option<u8> {
        self.confidence.filter(|_| ask.ask_confidence)
    }

    /// Why the draft waits for review, when `view` shows its question as `ask`: the question is
    /// not the one the user answered, or the board has been read anew since.
    pub fn review(&self, ask: &Ask, view: View) -> Option<Review> {
        if self.busy() {
            None
        } else if !self.basis.asks_same(ask) {
            Some(Review::Changed)
        } else if self.view != view {
            Some(if self.unrecorded {
                Review::Unrecorded
            } else {
                Review::Reread
            })
        } else {
            None
        }
    }

    /// The user reviewed the draft: it answers `ask`, as `view` shows it.
    fn keep(&mut self, ask: &Ask, view: View) {
        self.basis = ask.clone();
        self.view = view;
        self.unrecorded = false;
        self.edited();
    }

    /// An edit clears an earlier failure: what failed is no longer what is shown.
    fn edited(&mut self) {
        if matches!(self.phase, Phase::Failed(_)) {
            self.phase = Phase::Ready;
        }
    }

    /// Types `text` over `at`, bytes of the note that the platform names, or else over what is
    /// selected, unless it would take the note past [`NOTE_BYTES`]: then nothing changes, and the
    /// draft says so. While something waits, whether it had room is for the answers to settle.
    fn type_text(&mut self, at: Option<Kept>, text: &str) {
        // A note's line break is `\n`, as a paste's is.
        let text = text.replace("\r\n", "\n");
        let note = &mut self.note;
        if note.waiting.type_text(&mut note.text, at, &text).is_some() {
            self.edited();
        } else {
            self.phase = Phase::Failed(format!(
                "The note is full: it holds at most {}.",
                byte_size(NOTE_BYTES)
            ));
        }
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

    /// What a key's `edit` does to the note.
    fn edit(&mut self, edit: Edit) {
        let note = &mut self.note;
        if note.waiting.edit(&mut note.text, edit) {
            self.edited();
        }
    }

    /// The clipboard answered `id`, if it waits in the note: a paste with `pasted`, or with
    /// nothing; a Cut with its text, refused, or with nothing, taken. A paste, or typing, that had
    /// no room once nothing before it waited lands nowhere, and the draft says why. What is in
    /// `keep` follows its text. Returns whether the note or what the draft says changed.
    fn settle(&mut self, id: u64, pasted: Option<Pasted>, keep: &mut [Kept]) -> bool {
        let note = &mut self.note;
        let pasted = pasted.filter(|pasted| pasted.len() != 0);
        let Some(heard) = note.waiting.came(&mut note.text, id, pasted, keep) else {
            return false;
        };
        if heard.changed {
            self.edited();
        }
        if let Some(size) = &heard.refused {
            self.phase = Phase::Failed(format!(
                "Too long to paste: {size}. A note holds at most {}.",
                byte_size(NOTE_BYTES)
            ));
        } else if heard.full {
            self.phase = Phase::Failed(format!(
                "The note is full: it holds at most {}.",
                byte_size(NOTE_BYTES)
            ));
        }
        heard.changed || heard.refused.is_some() || heard.full
    }

    pub fn picked(&self, ask: &Ask) -> Option<usize> {
        let pick = self.pick.as_deref()?;
        ask.options.iter().position(|option| option.id == pick)
    }

    /// Picks `index`, or unpicks it if it is the pick.
    fn toggle(&mut self, ask: &Ask, index: usize) {
        let Some(option) = ask.options.get(index) else {
            return;
        };
        self.edited();
        self.pick = (self.picked(ask) != Some(index)).then(|| option.id.clone());
    }

    fn select(&mut self, ask: &Ask, index: usize) {
        if let Some(option) = ask.options.get(index) {
            self.edited();
            self.pick = Some(option.id.clone());
        }
    }

    /// Moves the pick down, or up, the list, wrapping. With none picked, down picks the first
    /// option and up the last.
    fn step(&mut self, ask: &Ask, previous: bool) {
        let count = ask.options.len();
        if count == 0 {
            return;
        }
        let index = match (self.picked(ask), previous) {
            (None | Some(0), true) => count - 1,
            (Some(index), true) => index - 1,
            (None, false) => 0,
            (Some(index), false) => (index + 1) % count,
        };
        self.select(ask, index);
    }

    /// Whether the draft has an answer to send, when `view` shows its question as `ask`: an
    /// option or a note that is more than whitespace, for the question and the opening of the
    /// board that the user answered, and not already sent. A draft whose question changed, or
    /// that an earlier reading of the board showed, is reviewed first. It reads none of the note,
    /// so the drawer can ask on every frame. Whether the note is whole is
    /// [`Answering::pasting`]'s to say.
    pub fn can_send(&self, ask: &Ask, view: View) -> bool {
        !self.busy()
            && self.review(ask, view).is_none()
            && (self.picked(ask).is_some() || self.note.has_words())
    }

    /// What sending this draft would write, if it can be sent: the option and the trimmed note,
    /// left out if it is empty, in the opening of the board that it was composed in. It names the
    /// question's revision as `ask` shows it, so the host refuses it if the question has changed
    /// since.
    pub fn answer(&self, ask: &Ask, view: View) -> Option<Answer> {
        self.can_send(ask, view).then(|| Answer {
            ask: ask.id.clone(),
            rev: ask.rev,
            option: self.picked(ask).map(|index| ask.options[index].id.clone()),
            note: self.note.has_words().then(|| self.note.words().to_owned()),
            confidence: self.confidence(ask),
            epoch: self.view.1,
        })
    }
}

/// Whitespace runs at least this long that a paste brings are kept apart in its note, so that
/// Backspace never reads one back a character at a time.
const GAP: usize = 4096;

/// The most a note holds, in bytes: a paste or a key that would take it past this is refused, and
/// says so. So what the UI thread does with a note, Enter's copy of it included, is short, and any
/// answer fits what a host can send back, even as JSON escapes it at its longest, six bytes for one,
/// well within the 16 MiB of an object that easld sends.
pub(crate) const NOTE_BYTES: usize = 1 << 20;

/// A size in bytes, as the drawer shows it.
pub(crate) fn byte_size(bytes: usize) -> String {
    match bytes {
        ..1024 => format!("{bytes} B"),
        1024..0x10_0000 => format!("{} KiB", (bytes + 512) / 1024),
        _ => format!("{:.1} MiB", bytes as f64 / f64::from(0x10_0000)),
    }
}

/// An answer's note, and the pastes that wait for the clipboard to land in it and its Cuts that
/// wait to hear whether it took their text, which stay with the draft whatever has the keys.
#[derive(Default)]
pub(crate) struct Note {
    text: Words,
    waiting: Waiting<Words>,
}

impl Note {
    pub fn input(&self) -> &TextInput {
        &self.text.input
    }

    /// It has more than whitespace.
    pub fn has_words(&self) -> bool {
        self.text.words.is_some()
    }

    /// The note without its leading and trailing whitespace.
    pub fn words(&self) -> &str {
        let Words { input, words, .. } = &self.text;
        words.map_or("", |(start, end)| &input.text()[start..end])
    }

    /// Ctrl+V: a paste over what is selected, which waits for the clipboard as this ID.
    fn paste(&mut self) -> u64 {
        self.waiting.paste(&mut self.text)
    }

    /// Ctrl+X: what is selected goes, and waits to hear whether the clipboard took it, as this ID.
    fn cut(&mut self) -> u64 {
        self.waiting.cut(&mut self.text)
    }
}

/// A note's text, with its caret, and where its words start and end: what lies between is the
/// answer's note, and a note without words is none. Kept as the note changes, so that neither the
/// drawer on every frame nor Enter reads the whole of a long paste, and a paste's own text is read
/// off the UI thread ([`Pasted::new`]).
#[derive(Clone)]
struct Words {
    input: TextInput,
    /// The first character that is not whitespace, and the end of the last one.
    words: Option<(usize, usize)>,
    /// Whitespace runs of at least [`GAP`] bytes that pastes brought, in order. Typing never adds
    /// one, and they need not be whole: one may run on past its end, as typed whitespace does.
    gaps: Vec<Range<usize>>,
}

impl Default for Words {
    fn default() -> Self {
        Self {
            input: TextInput::limited(String::new(), LINES, NOTE_BYTES),
            words: None,
            gaps: Vec::new(),
        }
    }
}

impl Words {
    /// The first character from `start` on that is not whitespace, past the gaps a paste brought.
    fn first_word_start(&self, mut start: usize) -> Option<usize> {
        let text = self.input.text();
        let mut gaps = &self.gaps[self.gaps.partition_point(|gap| gap.end <= start)..];
        loop {
            let ceiling = gaps.first().map_or(text.len(), |gap| gap.start.max(start));
            if let Some((index, _)) = text[start..ceiling]
                .char_indices()
                .find(|(_, c)| !c.is_whitespace())
            {
                return Some(start + index);
            }
            let (gap, after) = gaps.split_first()?;
            (start, gaps) = (gap.end, after);
        }
    }

    /// The end of the last character before `end` that is not whitespace. The gaps a paste brought
    /// are skipped whole, so this reads at most what lies between them.
    fn last_word_end(&self, mut end: usize) -> Option<usize> {
        let text = self.input.text();
        let mut gaps = &self.gaps[..self.gaps.partition_point(|gap| gap.start < end)];
        loop {
            let floor = gaps.last().map_or(0, |gap| gap.end.min(end));
            if let Some((index, c)) = text[floor..end]
                .char_indices()
                .rev()
                .find(|(_, c)| !c.is_whitespace())
            {
                return Some(floor + index + c.len_utf8());
            }
            let (gap, before) = gaps.split_last()?;
            (end, gaps) = (gap.start, before);
        }
    }
}

impl Doc for Words {
    type Paste = Pasted;

    fn input(&self) -> &TextInput {
        &self.input
    }

    fn input_mut(&mut self) -> &mut TextInput {
        &mut self.input
    }

    /// A word that went is looked for anew from where the range was, past the gaps a paste
    /// brought, so this reads at most what lies between them.
    fn removed(&mut self, range: Range<usize>) {
        let len = range.len();
        let moved = |at: usize| {
            if at <= range.start {
                at
            } else if at <= range.end {
                range.start
            } else {
                at - len
            }
        };
        self.gaps = std::mem::take(&mut self.gaps)
            .into_iter()
            .map(|gap| moved(gap.start)..moved(gap.end))
            .filter(|gap| !gap.is_empty())
            .collect();
        if let Some((start, end)) = self.words {
            let start = if start < range.start || start >= range.end {
                Some(moved(start))
            } else {
                self.first_word_start(range.start)
            };
            let end = if end <= range.start || end > range.end {
                Some(moved(end))
            } else {
                self.last_word_end(range.start)
            };
            self.words = start.zip(end);
        }
    }

    /// What `paste` brought goes in with where its words and gaps are, which it knows; what was
    /// typed, short, is read for its words, and brings no gap.
    fn inserted(&mut self, at: usize, length: usize, paste: Option<&Pasted>) {
        let (words, gaps) = match paste {
            Some(paste) => (paste.words, paste.gaps.as_slice()),
            None => (words_in(&self.input.text()[at..at + length]), &[][..]),
        };
        // What follows `at` moves on by the paste's length, and a gap that `at` falls in parts
        // around it.
        let mut after = self
            .gaps
            .split_off(self.gaps.partition_point(|gap| gap.end <= at));
        if let Some(gap) = after.first_mut()
            && gap.start < at
        {
            self.gaps.push(gap.start..at);
            gap.start = at;
        }
        self.gaps
            .extend(gaps.iter().map(|gap| gap.start + at..gap.end + at));
        self.gaps.extend(
            after
                .into_iter()
                .map(|gap| gap.start + length..gap.end + length),
        );
        let moved = self.words.map(|(start, end)| {
            (
                if start >= at { start + length } else { start },
                if end > at { end + length } else { end },
            )
        });
        let pasted = words.map(|(start, end)| (start + at, end + at));
        self.words = match (moved, pasted) {
            (Some(note), Some(pasted)) => Some((note.0.min(pasted.0), note.1.max(pasted.1))),
            (note, pasted) => note.or(pasted),
        };
    }
}

/// Where the words of `text` start and end: its first character that is not whitespace, and the
/// end of its last one.
fn words_in(text: &str) -> Option<(usize, usize)> {
    let start = text.find(|c: char| !c.is_whitespace())?;
    let end = text.trim_end().len();
    Some((start, end))
}

/// The clipboard's text, made ready to land in a note: a long paste takes a while to read through,
/// which [`Pasted::new`] does off the UI thread, so that landing it there reads none of it.
#[derive(Clone)]
pub(crate) struct Pasted {
    text: String,
    /// As for [`Note`], within the paste.
    words: Option<(usize, usize)>,
    gaps: Vec<Range<usize>>,
    /// Its length in bytes. A paste longer than a note holds keeps none of its text.
    len: usize,
    /// The clipboard held more than a note can take, so `len` is only a lower bound.
    cut: bool,
}

impl Pasted {
    /// The clipboard's `text`, with each Windows line break, `\r\n`, as the note's `\n`; a `\r`
    /// on its own stays. See [`Self::exact`].
    pub fn new(text: String) -> Self {
        let text = if text.contains("\r\n") {
            text.replace("\r\n", "\n")
        } else {
            text
        };
        Self::prepare(text, text_input::normalized_line)
    }

    /// `text` as it is, as a Cut's comes back, and where its words and its long runs of
    /// whitespace are. Text longer than a note holds is let go here, off the UI thread, which only
    /// says that it was too long.
    pub fn exact(text: String) -> Self {
        Self::prepare(text, text_input::one_line)
    }

    pub(crate) fn for_canvas(text: String) -> Self {
        Self { len: text.len(), text, words: None, gaps: Vec::new(), cut: false }
    }

    fn prepare(text: String, first_line: fn(&str) -> &str) -> Self {
        let len = text.len();
        if len > NOTE_BYTES {
            // A field of one line takes its start.
            let head = first_line(&text).to_owned();
            return Self {
                text: head,
                words: None,
                gaps: Vec::new(),
                len,
                cut: false,
            };
        }
        let (mut words, mut gaps, mut space) = (None, Vec::new(), 0);
        for (index, c) in text.char_indices() {
            if c.is_whitespace() {
                continue;
            }
            if index - space >= GAP {
                gaps.push(space..index);
            }
            space = index + c.len_utf8();
            words = Some((words.map_or(index, |(first, _)| first), space));
        }
        if len - space >= GAP {
            gaps.push(space..len);
        }
        Self {
            text,
            words,
            gaps,
            len,
            cut: false,
        }
    }

    /// A paste refused after reading `len` bytes, without counting any remaining text, which
    /// starts with `head`, as much as a field of one line takes of it ([`text_input::line_head`]).
    #[cfg(any(target_os = "linux", test))]
    pub fn cut(len: usize, head: String) -> Self {
        Self {
            text: head,
            words: None,
            gaps: Vec::new(),
            len,
            cut: true,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// Its length, as a refused paste says it.
    pub fn size(&self) -> String {
        let size = byte_size(self.len);
        if self.cut {
            format!("at least {size}")
        } else {
            size
        }
    }

    /// Its text: of a paste longer than a note holds, only what a field of one line takes of its
    /// start.
    pub fn into_text(self) -> String {
        self.text
    }

    /// The first line of clipboard text, without treating a literal CR as part of its LF.
    pub fn into_line(mut self) -> String {
        let len = text_input::normalized_line(&self.text).len();
        self.text.truncate(len);
        self.text
    }
}

impl Paste for Pasted {
    fn text(&self) -> &str {
        &self.text
    }

    fn len(&self) -> usize {
        self.len
    }

    fn size(&self) -> String {
        Pasted::size(self)
    }
}

/// Where the keys that compose an answer go.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) enum Keys {
    /// To the drawer: no answer has them.
    #[default]
    Browse,
    /// To `ask`'s draft, and with `typing`, into its note. Only the user gives an ask the keys,
    /// with `A` or a click on one of its options or its note, and it keeps them only while it is
    /// open and highlighted. `session` tells one stretch of typing from the next.
    Compose {
        ask: String,
        typing: bool,
        session: u64,
    },
    /// The ask whose note had the keys has left the board. The rest of what the user types is
    /// not taken for shortcuts or for another ask's answer: keys do nothing until Esc.
    Orphaned,
}

/// The paste that the clipboard's text goes to, or the Cut whose text comes back unless the
/// clipboard takes it: [`Answering::paste`] places it in the note that asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PasteTarget {
    id: u64,
    /// The stretch of typing that asked for it. A paste lands only while it lasts; a Cut's text
    /// comes back to its draft whatever has the keys.
    session: u64,
    cut: bool,
}

impl PasteTarget {
    /// The stretch of typing that asked for the paste: a read of the clipboard for it serves no
    /// other.
    pub fn session(self) -> u64 {
        self.session
    }

    /// The paste's ID, which its read of the clipboard is for.
    pub fn id(self) -> u64 {
        self.id
    }
}

/// What a key did to the answers.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Act {
    /// Nothing: it is the drawer's or the board's.
    Pass,
    /// It is an answer's, and changed nothing that shows.
    Kept,
    /// It is an answer's, and changed what shows.
    Changed,
    /// Send this ask's draft.
    Send(String),
    /// Read the clipboard off the UI thread, then hand its text to [`Answering::paste`]. The
    /// note shows that it waits for it.
    Paste(PasteTarget),
    /// Put this text, which Copy took from the note, on the clipboard.
    Copy(String),
    /// Put this text, which Cut took from the note, on the clipboard: unless the clipboard takes
    /// it, it goes back to [`Answering::paste`] for this target, where it was cut from.
    Cut(String, PasteTarget),
    /// A key that may type into the note: it goes on to the platform, which commits the text it
    /// types, if any, to [`Answering::commit_text`].
    Input,
}

/// The drafts, by ask, and where the keys that compose them go.
#[derive(Default)]
pub(crate) struct Answering {
    drafts: HashMap<String, Draft>,
    keys: Keys,
    /// Where the user last took up an answer, and so where its caret shows while it has the keys.
    pub place: Place,
    /// The last [`Keys::Compose`] session.
    sessions: u64,
    /// The pastes that wait for the clipboard, each in its draft's note, in the order they were
    /// asked for, all of the stretch of typing that types into a note now, until they land: the
    /// moment it ends, they go, even those that the clipboard answered and that wait for another
    /// to land first ([`Self::hand`]).
    pastes: Vec<PasteTarget>,
    /// The stretches of typing whose pastes went, whose reads of the clipboard are to stop
    /// ([`Self::abandoned`]).
    ended: Vec<u64>,
    /// The key that went down last and has not come up since, as [`Keystroke::key`] names it: a
    /// press of it now repeats it. X11 reports a held key's repeats as presses of their own, and
    /// only its release tells them apart. Only the key pressed last repeats.
    down: Option<String>,
    /// That key's press opened or closed a dialog, which its repeats must not reach.
    latched: bool,
    /// The view of the board as it shows now: answers started now are composed in it.
    view: View,
    /// What an input method composes in the note that keys type into, which goes into it only
    /// once it commits.
    composition: Composition,
}

impl Answering {
    pub fn draft(&self, ask: &str) -> Option<&Draft> {
        self.drafts.get(ask)
    }

    /// The view of the board as it shows now.
    pub fn view(&self) -> View {
        self.view
    }

    /// Why `ask`'s draft waits for review, if it does.
    pub fn review(&self, ask: &Ask) -> Option<Review> {
        self.drafts.get(&ask.id)?.review(ask, self.view)
    }

    pub fn keys(&self) -> &Keys {
        &self.keys
    }

    /// Keys go to `ask`'s draft.
    pub fn composing(&self, ask: &str) -> bool {
        matches!(&self.keys, Keys::Compose { ask: id, .. } if id == ask)
    }

    /// Keys go to `ask`'s draft as `place` shows it.
    pub fn composing_at(&self, ask: &str, place: Place) -> bool {
        self.place == place && self.composing(ask)
    }

    /// Keys type into `ask`'s note as `place` shows it.
    pub fn typing_at(&self, ask: &str, place: Place) -> bool {
        self.place == place && self.typing(ask)
    }

    /// Keys type into `ask`'s note.
    pub fn typing(&self, ask: &str) -> bool {
        matches!(&self.keys, Keys::Compose { ask: id, typing: true, .. } if id == ask)
    }

    /// The note that keys type into, unless it is on its way: where the platform commits text.
    pub fn typing_note(&self) -> Option<&TextInput> {
        let Keys::Compose {
            ask, typing: true, ..
        } = &self.keys
        else {
            return None;
        };
        self.drafts
            .get(ask)
            .filter(|draft| !draft.busy())
            .map(|draft| draft.note.input())
    }

    /// What an input method composes in the note that keys type into.
    pub fn composition(&self) -> &Composition {
        &self.composition
    }

    /// Text the platform commits while keys type into a note that is not on its way: what a key
    /// typed, AltGr's character and the one a dead key composes with the next key among them, or
    /// an input method's, over `range` of the note as it shows, with what an input method
    /// composes, in UTF-16 units, if it names one, or else over what it composed, or what is
    /// selected ([`Composition::commit`]). Returns whether what shows changed.
    pub fn commit_text(&mut self, range: Option<Range<usize>>, text: &str) -> bool {
        let Keys::Compose {
            ask, typing: true, ..
        } = &self.keys
        else {
            return false;
        };
        let Some(draft) = self.drafts.get_mut(ask).filter(|draft| !draft.busy()) else {
            return false;
        };
        let commit = self.composition.commit(draft.note.input(), range, text);
        draft.take(commit)
    }

    /// What an input method composes now in the note that keys type into
    /// ([`Composition::mark`]), as AppKit counts the range it names on macOS. Returns whether what
    /// shows changed.
    pub fn mark_text(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) -> bool {
        let Keys::Compose {
            ask, typing: true, ..
        } = &self.keys
        else {
            return false;
        };
        let Some(draft) = self.drafts.get(ask).filter(|draft| !draft.busy()) else {
            return false;
        };
        let relative = cfg!(target_os = "macos");
        self.composition
            .mark(draft.note.input(), range, text, selected, relative)
    }

    /// The input method stopped composing in the note that keys type into: what it composed stays
    /// if `accept`, as AppKit's `unmarkText` has it, or else goes. Returns whether what shows
    /// changed.
    pub fn unmark_text(&mut self, accept: bool) -> bool {
        if !accept {
            return self.composition.unmark();
        }
        let Keys::Compose {
            ask, typing: true, ..
        } = &self.keys
        else {
            return self.composition.unmark();
        };
        let Some(draft) = self.drafts.get_mut(ask).filter(|draft| !draft.busy()) else {
            return self.composition.unmark();
        };
        let commit = self.composition.accept(draft.note.input());
        draft.take(commit)
    }

    /// A paste in the stretch of typing `session`, which types into a note now, waits for the
    /// clipboard as `id` in its draft's note.
    fn wait(&mut self, session: u64, id: u64) -> PasteTarget {
        let paste = PasteTarget {
            id,
            session,
            cut: false,
        };
        self.pastes.push(paste);
        paste
    }

    /// The keys go to `keys`. What an input method composes goes. Should that end the stretch of
    /// typing that types into a note, its pastes go at once, before any answer of the clipboard
    /// can land what waited for them, and the read for them is to stop.
    fn hand(&mut self, keys: Keys) {
        self.composition.unmark();
        self.keys = keys;
        let live = match &self.keys {
            Keys::Compose {
                typing: true,
                session,
                ..
            } => Some(*session),
            _ => None,
        };
        self.forget(|paste| Some(paste.session) == live);
    }

    /// Lets go of the pastes that `keep` does not keep, which never land: every one of them goes
    /// before anything lands, so that none lands on the way, then what waited for them in their
    /// notes lands. Their stretches' reads are to stop.
    fn forget(&mut self, keep: impl Fn(&PasteTarget) -> bool) {
        let (kept, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pastes)
            .into_iter()
            .partition(|paste| keep(paste));
        self.pastes = kept;
        if gone.is_empty() {
            return;
        }
        for paste in &gone {
            if !self.ended.contains(&paste.session) {
                self.ended.push(paste.session);
            }
        }
        for draft in self.drafts.values_mut() {
            for paste in &gone {
                draft.settle(paste.id, None, &mut []);
            }
        }
        self.tidy();
    }

    /// Lets go of the pastes that no note waits for any more: they landed, or never will.
    fn tidy(&mut self) {
        let drafts = &self.drafts;
        self.pastes.retain(|paste| {
            drafts
                .values()
                .any(|draft| draft.note.waiting.holds(paste.id))
        });
    }

    /// Whether something waits to land in `ask`'s note, which is not whole until it does: the
    /// text of a Cut, whatever has the keys meanwhile, or a paste of the stretch of typing that
    /// types into the note now. A paste of a stretch that ended went with it ([`Self::hand`]).
    pub fn pasting(&self, ask: &str) -> bool {
        self.drafts
            .get(ask)
            .is_some_and(|draft| !draft.note.waiting.is_empty())
    }

    /// Whether Enter or the Answer button would send `ask`'s draft now: it can be sent, and
    /// nothing waits to land in its note. Cheap enough for every frame.
    pub fn can_send(&self, ask: &Ask) -> bool {
        self.drafts
            .get(&ask.id)
            .is_some_and(|draft| draft.can_send(ask, self.view))
            && !self.pasting(&ask.id)
    }

    /// What sending `ask`'s draft would write, if it can be sent: in the opening of the board
    /// that shows now, the one that it was composed or reviewed in.
    pub fn answer(&self, ask: &Ask) -> Option<Answer> {
        if self.pasting(&ask.id) {
            return None;
        }
        self.drafts.get(&ask.id)?.answer(ask, self.view)
    }

    fn compose(&mut self, ask: &str, typing: bool) {
        let session = self.stretch();
        self.hand(Keys::Compose {
            ask: ask.to_owned(),
            typing,
            session,
        });
    }

    /// A new stretch of typing that no answer's shares, as the note editor's is: a read of the
    /// clipboard for its pastes serves no other.
    pub fn stretch(&mut self) -> u64 {
        self.sessions += 1;
        self.sessions
    }

    /// `A`: starts an answer to `ask`, or takes up the one in progress, and gives it the keys. An
    /// ask without options types its note. It sends nothing.
    pub fn begin(&mut self, ask: &Ask) {
        let view = self.view;
        let draft = self
            .drafts
            .entry(ask.id.clone())
            .or_insert_with(|| Draft::start(ask, view));
        if !draft.busy() {
            self.compose(&ask.id, ask.options.is_empty());
        }
    }

    /// Gives `ask`'s answer the keys as a key that picks one of its options does, with nothing
    /// picked if there is none in progress.
    pub fn turn_to(&mut self, ask: &Ask) {
        let view = self.view;
        self.drafts.entry(ask.id.clone()).or_insert_with(|| Draft::blank(ask, view));
        self.resume(&ask.id, false);
    }

    pub fn resume(&mut self, ask: &str, typing: bool) {
        if self.draft(ask).is_some_and(|draft| !draft.busy()) {
            self.compose(ask, typing);
        }
    }

    /// A click on an option picks it, or unpicks it, and gives the ask the keys. It sends nothing.
    pub fn click_option(&mut self, ask: &Ask, index: usize) {
        let view = self.view;
        let draft = self
            .drafts
            .entry(ask.id.clone())
            .or_insert_with(|| Draft::blank(ask, view));
        if draft.busy() {
            return;
        }
        draft.toggle(ask, index);
        if !self.composing(&ask.id) {
            self.compose(&ask.id, false);
        }
    }

    /// Says how sure the user is, from 0 to 1, or no longer says it, starting an answer if there is
    /// none.
    pub fn set_confidence(&mut self, ask: &Ask, sure: Option<f64>) {
        let view = self.view;
        let draft = self
            .drafts
            .entry(ask.id.clone())
            .or_insert_with(|| Draft::blank(ask, view));
        if draft.busy() || !ask.ask_confidence {
            return;
        }
        let sure = sure.map(|sure| ((sure.clamp(0., 1.) * 100. / SURE_STEP).round() * SURE_STEP) as u8);
        if draft.confidence != sure {
            draft.confidence = sure;
            draft.edited();
        }
        if !self.composing(&ask.id) {
            self.compose(&ask.id, false);
        }
    }

    /// A click on the note types into it, starting an answer if there is none.
    pub fn click_note(&mut self, ask: &Ask) {
        let view = self.view;
        let draft = self
            .drafts
            .entry(ask.id.clone())
            .or_insert_with(|| Draft::blank(ask, view));
        if !draft.busy() && !self.typing(&ask.id) {
            self.compose(&ask.id, true);
        }
    }

    /// Cancel, or Esc while choosing: drops the answer, unless it is sending or sent.
    pub fn discard(&mut self, ask: &str) {
        if self.drafts.get(ask).is_some_and(|draft| !draft.busy()) {
            self.drafts.remove(ask);
            if self.composing(ask) {
                self.hand(Keys::Browse);
            }
        }
    }

    /// Enter, or the Answer button: sends `ask`'s answer. If the draft waits for review, because
    /// the board shows its question otherwise, or anew, since the user composed it, it sends
    /// nothing: it takes the answer as reviewed for the question as it is now, in the opening of
    /// the board that shows now, which the next Enter or click sends. A note that waits for a
    /// paste, or for a Cut's text to come back, waits to be sent too.
    pub fn confirm(&mut self, ask: &Ask) -> Act {
        let (view, waits) = (self.view, self.pasting(&ask.id));
        let Some(draft) = self.drafts.get_mut(&ask.id).filter(|draft| !draft.busy()) else {
            return Act::Kept;
        };
        if draft.review(ask, view).is_some() {
            draft.keep(ask, view);
            return Act::Changed;
        }
        if !waits && draft.can_send(ask, view) {
            Act::Send(ask.id.clone())
        } else {
            Act::Kept
        }
    }

    /// `ask`'s answer is on its way, from the view it was composed in, and `task` waits for the
    /// host's reply. What an input method composes in its note goes: it is no part of the answer.
    pub fn sending(&mut self, ask: &str, task: Task<()>) {
        if self.typing(ask) {
            self.composition.unmark();
        }
        if let Some(draft) = self.drafts.get_mut(ask) {
            draft.phase = Phase::Sending;
            draft.task = Some(task);
        }
    }

    /// `ask` is being dismissed, and `task` waits for the host's reply. What the user composed for
    /// it stays, should the host refuse.
    pub fn dismissing(&mut self, ask: &Ask, task: Task<()>) {
        let view = self.view;
        let draft = self
            .drafts
            .entry(ask.id.clone())
            .or_insert_with(|| Draft::blank(ask, view));
        draft.dismissed = Some(view);
        draft.phase = Phase::Sending;
        draft.task = Some(task);
        if self.composing(&ask.id) {
            self.hand(Keys::Browse);
        }
    }

    /// The host's verdict on `ask`'s answer, or why it went unsent. A recorded answer hands the
    /// keys back to the drawer. Returns whether the draft is still there to show it.
    pub fn settle(&mut self, ask: &str, outcome: Result<(), String>) -> bool {
        let sent = outcome.is_ok();
        if !Self::settle_draft(&mut self.drafts, ask, outcome) {
            return false;
        }
        if sent && self.composing(ask) {
            self.hand(Keys::Browse);
        }
        true
    }

    pub(crate) fn settle_draft(
        drafts: &mut HashMap<String, Draft>,
        ask: &str,
        outcome: Result<(), String>,
    ) -> bool {
        let Some(draft) = drafts.get_mut(ask) else {
            return false;
        };
        draft.task = None;
        draft.phase = match outcome {
            Ok(()) => Phase::Sent,
            Err(problem) => {
                draft.dismissed = None;
                Phase::Failed(problem)
            }
        };
        true
    }

    /// The highlight moved to `cursor`: an answer composed in the drawer keeps the keys only on its
    /// own row.
    pub fn highlight(&mut self, cursor: Option<&str>) {
        self.keep_at(Place::Panel, cursor);
    }

    /// `selected` is the one selected tile: an answer composed on a tile keeps the keys only while
    /// that is the tile. Returns whether it lost them.
    pub fn follow_selection(&mut self, selected: Option<&str>) -> bool {
        self.keep_at(Place::Tile, selected)
    }

    /// A press on the board, off a question's controls: what the user types next is no longer meant
    /// for a question that left its tile while its note had the keys.
    pub fn leave_tile(&mut self, selected: Option<&str>) -> bool {
        if self.place == Place::Tile && self.keys == Keys::Orphaned {
            self.hand(Keys::Browse);
            return true;
        }
        self.follow_selection(selected)
    }

    fn keep_at(&mut self, place: Place, at: Option<&str>) -> bool {
        let gone = self.place == place
            && matches!(&self.keys, Keys::Compose { ask, .. } if at != Some(ask.as_str()));
        if gone {
            self.hand(Keys::Browse);
        }
        gone
    }

    /// The drawer closed, or the user clicked a row: the keys go back to the drawer.
    pub fn release(&mut self) {
        self.hand(Keys::Browse);
    }

    /// The viewer leaves the board, and its drafts: the stretches of typing whose reads of the
    /// clipboard are to stop.
    pub fn leave_board(&mut self) -> Vec<u64> {
        drop(self.take_drafts());
        self.abandoned()
    }

    pub(crate) fn take_drafts(&mut self) -> HashMap<String, Draft> {
        self.release();
        std::mem::take(&mut self.drafts)
    }

    pub(crate) fn restore_drafts(&mut self, drafts: HashMap<String, Draft>) {
        self.drafts = drafts;
    }

    /// Whether `stroke` repeats the key held down, as the platform says if `held`, or else as the
    /// latch on the key pressed last does: from its press until [`Self::key_up`], another key's
    /// press, or [`Self::blur`]. A press that does not repeat is the key down now. The latch spans
    /// the switcher, Find, and the inspector too.
    pub fn held(&mut self, stroke: &Keystroke, held: bool) -> bool {
        if held || self.repeats(stroke) {
            return true;
        }
        self.down = Some(stroke.key.clone());
        self.latched = false;
        false
    }

    /// Whether `stroke` repeats the key held down, without taking it as a press.
    pub fn repeats(&self, stroke: &Keystroke) -> bool {
        self.down.as_deref() == Some(stroke.key.as_str())
    }

    /// The key held down opened or closed a dialog: until it comes up, its repeats do nothing. On
    /// X11 the window's own record of its keys latches the key by its keycode too, which Shift does
    /// not change as it changes the key's name; this latch, by the name, is for a press that the
    /// record lacks, and for the platforms that tell a repeat themselves.
    pub fn latch(&mut self) {
        self.latched = self.down.is_some();
    }

    /// Whether `stroke` repeats a key held down since its press opened or closed a dialog, by the
    /// key's name.
    pub fn latched(&self, stroke: &Keystroke) -> bool {
        self.latched && self.repeats(stroke)
    }

    /// A snapshot from `view` that shows these open `asks`. Drafts leave with their asks, and so
    /// do the keys, which no other ask inherits: keys that typed into a note that left do
    /// nothing until Esc. A draft composed in an earlier view waits for review before it can be
    /// sent in this one. An answer that the host recorded from an earlier view, which the board
    /// shows still open, never reached this board, as when the board was restored, over a new
    /// link or while the host had it closed: once reviewed, the draft can be sent again.
    pub fn install(&mut self, asks: &[Ask], view: View) {
        self.view = view;
        // The board can show an answer before the host's reply to it is read: the user is done with
        // its note either way.
        let sent = matches!(&self.keys, Keys::Compose { ask, .. } if self.drafts.get(ask).is_some_and(Draft::busy));
        self.drafts
            .retain(|id, _| asks.iter().any(|ask| &ask.id == id));
        if let Keys::Compose { ask, typing, .. } = &self.keys
            && !self.drafts.contains_key(ask)
        {
            let keys = if *typing && !sent {
                Keys::Orphaned
            } else {
                Keys::Browse
            };
            self.hand(keys);
        }
        for draft in self.drafts.values_mut() {
            if matches!(draft.phase, Phase::Sent) && draft.dismissed.unwrap_or(draft.view) < view {
                draft.phase = Phase::Ready;
                draft.unrecorded = draft.dismissed.take().is_none();
            }
        }
    }

    /// What `stroke` does to the answers, given the open `asks`. A held key repeats, and never
    /// sends: a key counts as held from its press until it comes up, as [`Self::held`] has it,
    /// even when the platform reports a repeat as a press, as X11 does.
    pub fn key(&mut self, asks: &[Ask], stroke: &Keystroke, held: bool) -> Act {
        let held = self.held(stroke, held);
        let (id, typing, session) = match &self.keys {
            Keys::Browse => return Act::Pass,
            Keys::Orphaned => {
                return if bare(stroke) && stroke.key == "escape" {
                    self.keys = Keys::Browse;
                    Act::Changed
                } else {
                    Act::Kept
                };
            }
            Keys::Compose {
                ask,
                typing,
                session,
            } => (ask.clone(), *typing, *session),
        };
        let ask = asks
            .iter()
            .find(|ask| ask.id == id)
            .expect("keys compose an open ask");
        let draft = self.drafts.get_mut(&id).expect("keys compose a draft");
        if typing {
            // A note on its way is final: its keys are still the note's, and do nothing but
            // leave it. What is on its way goes on.
            if draft.busy() {
                return if leaves_note(stroke) {
                    self.compose(&id, false);
                    Act::Changed
                } else {
                    Act::Kept
                };
            }
            return match note_key(&draft.note, stroke) {
                NoteKey::Edit(edit) => {
                    // A key that moves ends what an input method composes, which stays out of the
                    // note; one that erases ends it alone.
                    if !(self.composition.unmark() && matches!(edit, Edit::Erase(_))) {
                        draft.edit(edit);
                    }
                    Act::Changed
                }
                NoteKey::Kept => Act::Changed,
                NoteKey::Copy => Act::Copy(draft.note.input().selected().to_owned()),
                NoteKey::Cut => {
                    // What an input method composes goes first: its place would not follow.
                    self.composition.unmark();
                    let text = draft.note.input().selected().to_owned();
                    let id = draft.note.cut();
                    draft.edited();
                    Act::Cut(
                        text,
                        PasteTarget {
                            id,
                            session,
                            cut: true,
                        },
                    )
                }
                NoteKey::Leave => {
                    self.compose(&id, false);
                    Act::Changed
                }
                NoteKey::Paste => {
                    self.composition.unmark();
                    let paste = draft.note.paste();
                    draft.edited();
                    Act::Paste(self.wait(session, paste))
                }
                NoteKey::Send if held => Act::Kept,
                NoteKey::Send => self.confirm(ask),
                NoteKey::Newline => {
                    self.composition.unmark();
                    draft.type_text(None, "\n");
                    Act::Changed
                }
                NoteKey::Input => Act::Input,
                NoteKey::Ignored => Act::Kept,
            };
        }
        if draft.busy() || !bare(stroke) {
            return Act::Pass;
        }
        let options = ask.options.len();
        match stroke.key.as_str() {
            key @ ("left" | "right") if ask.ask_confidence => {
                let sure = draft.confidence.unwrap_or(50);
                let sure = if key == "left" { sure.saturating_sub(SURER) } else { sure + SURER };
                self.set_confidence(ask, Some(f64::from(sure) / 100.));
            }
            "up" | "k" if options > 0 => draft.step(ask, true),
            "down" | "j" if options > 0 => draft.step(ask, false),
            // Every digit picks while there are options to pick, so none of them zooms: one past
            // the last option picks nothing.
            key @ ("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9") if options > 0 => {
                let index = usize::from(key.as_bytes()[0] - b'1');
                if index >= options {
                    return Act::Kept;
                }
                draft.select(ask, index)
            }
            "tab" => self.compose(&id, true),
            "escape" => self.discard(&id),
            "enter" if held => return Act::Kept,
            "enter" => return self.confirm(ask),
            _ => return Act::Pass,
        }
        Act::Changed
    }

    /// A key came up: once up, it can act again.
    pub fn key_up(&mut self, stroke: &Keystroke) {
        if self.repeats(stroke) {
            self.down = None;
            self.latched = false;
        }
    }

    /// The window lost the keyboard, which takes the release of any key held down meanwhile: X11
    /// gives it to the window that has the keyboard then. So once the window has the keyboard back,
    /// a key's next press acts, as one let go in the other window must, even queued right behind
    /// the keyboard's return. GPUI tells an X11 repeat from a press neither then nor by the key it
    /// names: there the window's own record of its keys, which X11 tells the keys still down as the
    /// keyboard comes back, keeps a key held down all along held, and latched.
    pub fn blur(&mut self) {
        self.lift();
    }

    /// The key held down came up, or another key went down, as the platform says apart from its
    /// key-up events, of which GPUI drops some on X11: the key's next press acts.
    pub fn lift(&mut self) {
        self.down = None;
        self.latched = false;
    }

    fn waiting_draft(
        drafts: &mut HashMap<String, Draft>,
        target: PasteTarget,
    ) -> Option<(&String, &mut Draft)> {
        drafts
            .iter_mut()
            .find(|(_, draft)| draft.note.waiting.holds(target.id))
    }

    pub(crate) fn settle_parked_cut(
        drafts: &mut HashMap<String, Draft>,
        target: PasteTarget,
        refused: Option<Pasted>,
    ) {
        if let Some((_, draft)) = Self::waiting_draft(drafts, target) {
            draft.settle(target.id, refused, &mut []);
        }
    }

    /// The clipboard answered the paste `target` asked for, with `pasted`, or with nothing; or it
    /// did not take a Cut's text, `pasted`, or did. A paste's text replaces what it was asked for
    /// over in its note if the keys still type into that note in the same stretch of typing, once
    /// nothing that it waits for does, and a Cut's text comes back to its draft's note as long as
    /// the draft is there, whatever has the keys. A paste of a stretch that ended went with it
    /// ([`Self::hand`]), so it never lands. What an input method composes in the note that keys
    /// type into stays in place of what it replaces. Returns whether what shows changed.
    pub fn paste(&mut self, target: PasteTarget, pasted: Option<Pasted>) -> bool {
        let (typing, typed) = match &self.keys {
            Keys::Compose {
                ask,
                typing: true,
                session,
            } => (*session == target.session, Some(ask.as_str())),
            _ => (false, None),
        };
        let composition = &mut self.composition;
        let changed = Self::waiting_draft(&mut self.drafts, target)
            .is_some_and(|(ask, draft)| {
                // What waits for a paste into a note on its way shows nowhere.
                let shown = target.cut || (typing && !draft.busy());
                let composed = typed == Some(ask.as_str());
                let mut keep = composition.held().filter(|_| composed);
                let changed =
                    draft.settle(target.id, pasted.filter(|_| shown), keep.as_mut_slice());
                if composed {
                    composition.moved(draft.note.input(), keep);
                }
                changed || shown
            });
        self.tidy();
        changed
    }

    /// The stretches of typing that ended since this was last asked, whose pastes went then: the
    /// reads of the clipboard they waited for can stop at once. Each is told of once.
    pub fn abandoned(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.ended)
    }
}

/// A key pressed alone. With Shift, Control, Alt or Command, it is a chord, which no answer takes
/// unless it types into a note.
fn bare(stroke: &Keystroke) -> bool {
    let modifiers = stroke.modifiers;
    !(modifiers.control || modifiers.alt || modifiers.shift || modifiers.platform)
}

/// `event`'s key as a field takes it. AltGr on Windows types its character with Ctrl and Alt down,
/// and GPUI marks such a key to prefer as text: without its Ctrl, it reads as Option does on macOS,
/// a character typed with Alt, which every field lets go on to the platform to commit as text and
/// no Ctrl shortcut takes.
pub(crate) fn typed_key(event: &KeyDownEvent) -> Cow<'_, Keystroke> {
    let stroke = &event.keystroke;
    let m = stroke.modifiers;
    if event.prefer_character_input
        && m.control
        && m.alt
        && !m.platform
        && stroke
            .key_char
            .as_deref()
            .is_some_and(|text| !text.is_empty() && !text.chars().any(char::is_control))
    {
        let mut stroke = stroke.clone();
        stroke.modifiers.control = false;
        return Cow::Owned(stroke);
    }
    Cow::Borrowed(stroke)
}

/// Keys as GPUI reports them on Windows, then on X11 or Wayland, each with the text that the
/// platform commits to the input handler of a field that lets the key go on to it: "@" and "€",
/// typed with AltGr, then a dead `~` and an `n`, which type "ñ" together. On Windows AltGr comes
/// as Ctrl+Alt, marked to prefer as text; the dead key comes with its spacing accent but commits
/// nothing, and the `n` commits the "ñ" the two compose. On X11 and Wayland AltGr is no modifier
/// that GPUI names, and the dead key comes without text.
#[cfg(test)]
pub(crate) fn altgr_and_dead_keys() -> [[(KeyDownEvent, Option<&'static str>); 4]; 2] {
    let key = |altgr: bool, key: &str, text: Option<&str>, prefer: bool| KeyDownEvent {
        native_key_code: None,
        keystroke: Keystroke {
            modifiers: gpui::Modifiers {
                control: altgr,
                alt: altgr,
                ..Default::default()
            },
            key: key.into(),
            key_char: text.map(Into::into),
        },
        is_held: false,
        prefer_character_input: prefer,
    };
    [
        [
            (key(true, "q", Some("@"), true), Some("@")),
            (key(true, "e", Some("€"), true), Some("€")),
            (key(false, "~", Some("~"), true), None),
            (key(false, "n", Some("ñ"), false), Some("ñ")),
        ],
        [
            (key(false, "@", Some("@"), false), Some("@")),
            (key(false, "e", Some("€"), false), Some("€")),
            (key(false, "~", None, false), None),
            (key(false, "ntilde", Some("ñ"), false), Some("ñ")),
        ],
    ]
}

/// Esc or Tab, which take the keys from a note back to its answer's options. Control and Command
/// chords stay with the platform.
fn leaves_note(stroke: &Keystroke) -> bool {
    let modifiers = stroke.modifiers;
    !(modifiers.control || modifiers.platform) && matches!(stroke.key.as_str(), "escape" | "tab")
}

/// What a keystroke does while keys go to the note.
#[derive(Debug, PartialEq, Eq)]
enum NoteKey {
    /// It moves the caret or the selection, or erases.
    Edit(Edit),
    /// Copy or Cut with nothing selected: it does nothing.
    Kept,
    Copy,
    Cut,
    /// Shift+Enter: a new line.
    Newline,
    /// A key that types: the platform commits its text to [`Answering::commit_text`], a dead key's
    /// only once the next key composes a character with it.
    Input,
    Send,
    /// Esc: back to the options.
    Leave,
    Paste,
    /// Not the note's: a chord the platform or the window may own, or a key that types nothing.
    Ignored,
}

/// What `stroke` does to `note`. Control and Command chords are never text: only select all,
/// copy, cut, paste, and moving or erasing a word at a time are theirs, and the rest stay with the
/// platform.
fn note_key(note: &Note, stroke: &Keystroke) -> NoteKey {
    let modifiers = stroke.modifiers;
    if leaves_note(stroke) {
        return NoteKey::Leave;
    }
    if !(modifiers.control || modifiers.platform) && stroke.key == "enter" {
        return if modifiers.shift {
            NoteKey::Newline
        } else {
            NoteKey::Send
        };
    }
    match note.input().key(stroke) {
        Some(Key::Edit(edit)) => NoteKey::Edit(edit),
        Some(Key::Kept) => NoteKey::Kept,
        Some(Key::Copy) => NoteKey::Copy,
        Some(Key::Cut) => NoteKey::Cut,
        Some(Key::Paste) => NoteKey::Paste,
        None if modifiers.control || modifiers.platform => NoteKey::Ignored,
        None => match stroke.key_char.as_deref() {
            Some(text) if !text.is_empty() && !text.chars().any(char::is_control) => NoteKey::Input,
            _ => NoteKey::Ignored,
        },
    }
}

/// The words the drawer shows for a failed answer.
pub(crate) fn explain(error: &TransportError) -> String {
    match error {
        TransportError::Server { code, message } => match code.as_str() {
            "invalid_params" => match closed_as(message) {
                Some(status) => format!("Already {status}"),
                None => format!("Refused: {message}"),
            },
            "conflict" => "Changed on the host".into(),
            "not_found" => "Gone from the host".into(),
            "too_large" => "Not sent: the note is too large".into(),
            _ => format!("Refused ({code}): {message}"),
        },
        TransportError::Unsent => "Not sent: not connected".into(),
        TransportError::Unconfirmed => "Connection lost: may not have arrived".into(),
        other => other.to_string(),
    }
}

/// How the host says a question already closed: `question <id> is answered: only archived, …`.
fn closed_as(message: &str) -> Option<&'static str> {
    ["answered", "cancelled", "expired"]
        .into_iter()
        .find(|status| message.contains(&format!(" is {status}:")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_input::To;
    use easl_desktop::AskOption;

    fn option(id: &str, recommended: bool) -> AskOption {
        AskOption {
            id: id.into(),
            label: id.to_uppercase(),
            why: None,
            recommended,
        }
    }

    fn an_ask(options: Vec<AskOption>) -> Ask {
        named("obj_a", options)
    }

    fn named(id: &str, options: Vec<AskOption>) -> Ask {
        Ask {
            board: "brd_x".into(),
            id: id.into(),
            rev: 7,
            question: "Ship?".into(),
            asker: None,
            model: None,
            frame: None,
            options,
            context: vec![],
            ask_confidence: false,
            expires_at: None,
        }
    }

    fn typed(key: &'static str) -> Keystroke {
        Keystroke::parse(key).unwrap()
    }

    /// A key that types `text`, as the platform reports it.
    fn types(key: &str, text: &str, shift: bool) -> Keystroke {
        Keystroke {
            modifiers: gpui::Modifiers {
                shift,
                ..Default::default()
            },
            key: key.into(),
            key_char: Some(text.into()),
        }
    }

    /// Presses and releases each key of `keys`, as `Keystroke::parse` names it, or types it if it
    /// is a character, and returns what the last one did. A key that the note lets go on to the
    /// platform has its character committed to the note, as X11 commits it: it did what that did.
    fn press(answering: &mut Answering, asks: &[Ask], keys: &[&'static str]) -> Act {
        let mut act = Act::Pass;
        for key in keys {
            let stroke = match Keystroke::parse(key) {
                Ok(stroke) if key.chars().count() > 1 => stroke,
                _ => types(key, key, false),
            };
            act = answering.key(asks, &stroke, false);
            if act == Act::Input {
                let committed = stroke
                    .key_char
                    .as_deref()
                    .is_some_and(|text| answering.commit_text(None, text));
                act = if committed { Act::Changed } else { Act::Kept };
            }
            answering.key_up(&stroke);
        }
        act
    }

    fn paste_target(act: Act) -> PasteTarget {
        let Act::Paste(target) = act else {
            panic!("ctrl-v pastes, not {act:?}");
        };
        target
    }

    /// What the clipboard brings for a paste.
    fn pasted(text: &str) -> Option<Pasted> {
        Some(Pasted::new(text.into()))
    }

    fn ship() -> Ask {
        named(
            "obj_ship",
            vec![option("now", true), option("later", false)],
        )
    }

    fn badge() -> Ask {
        named(
            "obj_badge",
            vec![option("accent", false), option("muted", true)],
        )
    }

    fn note_only() -> Ask {
        named("obj_note", vec![])
    }

    /// Types `text` into the note a character at a time: each key goes on to the platform, which
    /// commits its character.
    fn type_into(answering: &mut Answering, asks: &[Ask], text: &str) {
        for c in text.chars() {
            let c = c.to_string();
            assert_eq!(
                answering.key(asks, &types(&c, &c, false), false),
                Act::Input
            );
            assert!(answering.commit_text(None, &c));
        }
    }

    /// Types `text` at the end of `note`.
    fn append(note: &mut Note, text: &str) {
        let end = note.input().len();
        note.waiting
            .type_text(&mut note.text, Some(Kept::new(end..end)), text);
    }

    fn note_text(answering: &Answering) -> &str {
        answering.draft("obj_note").unwrap().note.input().text()
    }

    #[test]
    fn a_note_edits_at_its_caret_and_its_waiting_pastes_follow_the_edits() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "héllo wörld");
        press(
            &mut answering,
            &asks,
            &["home", "right", "right", "right", "right", "right"],
        );
        type_into(&mut answering, &asks, " big");
        assert_eq!(note_text(&answering), "héllo big wörld");
        // What is selected, typing replaces.
        press(&mut answering, &asks, &["shift-end"]);
        type_into(&mut answering, &asks, "!");
        assert_eq!(note_text(&answering), "héllo big!");
        // A paste replaces what was selected when it was asked for, and leaves the caret after it.
        press(&mut answering, &asks, &["home"]);
        let selected = ["shift-right"; 5];
        press(&mut answering, &asks, &selected);
        let hi = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert!(answering.paste(hi, pasted("hi")));
        type_into(&mut answering, &asks, ",");
        assert_eq!(note_text(&answering), "hi, big!");
        // One that waits moves with what is typed before it, and keeps the caret where it is.
        let later = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        press(&mut answering, &asks, &["home"]);
        type_into(&mut answering, &asks, ">");
        assert!(answering.paste(later, pasted("[2]")));
        assert_eq!(note_text(&answering), ">hi,[2] big!");
        assert_eq!(answering.typing_note().unwrap().caret(), 1);
        // Copy takes the selection, and Cut erases it too.
        press(
            &mut answering,
            &asks,
            &[
                "end",
                "shift-left",
                "shift-left",
                "shift-left",
                "shift-left",
            ],
        );
        assert_eq!(
            press(&mut answering, &asks, &["ctrl-c"]),
            Act::Copy("big!".into())
        );
        assert_eq!(note_text(&answering), ">hi,[2] big!");
        let Act::Cut(cut, target) = press(&mut answering, &asks, &["ctrl-x"]) else {
            panic!("Ctrl+X cuts");
        };
        assert_eq!((cut.as_str(), note_text(&answering)), ("big!", ">hi,[2] "));
        assert!(answering.paste(target, None), "the clipboard took it");
        assert_eq!(
            press(&mut answering, &asks, &["ctrl-c"]),
            Act::Changed,
            "nothing to copy"
        );
        // Delete takes the character after the caret, and Backspace the one before it.
        press(
            &mut answering,
            &asks,
            &["home", "delete", "end", "backspace"],
        );
        assert_eq!(note_text(&answering), "hi,[2]");
        assert_eq!(
            answering.answer(&asks[0]).unwrap().note.as_deref(),
            Some("hi,[2]")
        );
    }

    /// A paste over `am` in `Team` waits; Left, then `!`: `!` stays, before what the paste
    /// replaces. With `X` selected, typing `X` then `!` types both.
    #[test]
    fn typing_at_the_start_of_a_waiting_paste_stays_and_retyping_a_selection_goes_past_it() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "Team");
        press(&mut answering, &asks, &["shift-left", "shift-left"]);
        let paste = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        press(&mut answering, &asks, &["left"]);
        type_into(&mut answering, &asks, "!");
        assert!(answering.paste(paste, pasted("X")));
        assert_eq!(note_text(&answering), "Te!X");
        press(&mut answering, &asks, &["end", "shift-left"]);
        type_into(&mut answering, &asks, "X!");
        assert_eq!(note_text(&answering), "Te!X!");
    }

    #[test]
    fn a_delayed_replacement_keeps_the_caret_across_a_temporary_crlf() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        let initial = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert!(answering.paste(initial, pasted("a\rX\nb")));
        press(&mut answering, &asks, &["up", "end", "shift-left"]);
        assert_eq!(
            answering.draft("obj_note").unwrap().note.input().selected(),
            "X"
        );
        let target = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert!(answering.paste(target, pasted("Y")));
        type_into(&mut answering, &asks, "!");
        assert_eq!(note_text(&answering), "a\rY!\nb");
    }

    /// A Cut's text stays gone once the clipboard takes it; if the clipboard does not, it comes
    /// back where it was cut from, as though the clipboard had refused it at once, before what was
    /// typed after End since. Until the note hears which, Enter sends nothing.
    #[test]
    fn a_cut_whose_text_the_clipboard_does_not_take_comes_back() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "keep this");
        press(&mut answering, &asks, &["shift-left"; 4]);
        let Act::Cut(text, cut) = press(&mut answering, &asks, &["ctrl-x"]) else {
            panic!("Ctrl+X cuts");
        };
        assert_eq!((text.as_str(), note_text(&answering)), ("this", "keep "));
        press(&mut answering, &asks, &["end"]);
        type_into(&mut answering, &asks, "!");
        assert!(!answering.can_send(&asks[0]));
        assert_eq!(press(&mut answering, &asks, &["enter"]), Act::Kept);
        assert!(answering.paste(cut, Some(Pasted::exact(text))));
        assert_eq!(note_text(&answering), "keep this!");
        assert!(answering.can_send(&asks[0]));
        press(&mut answering, &asks, &["shift-left"]);
        let Act::Cut(_, cut) = press(&mut answering, &asks, &["ctrl-x"]) else {
            panic!("Ctrl+X cuts");
        };
        assert!(answering.paste(cut, None));
        assert_eq!(note_text(&answering), "keep this");
    }

    /// `keep!`, `!` cut, then Tab to the options before the clipboard says whether it took it: the
    /// draft waits for the Cut, so Enter sends nothing, and the Cut's text comes back to its note
    /// though the note no longer has the keys, while a paste of the stretch of typing that ended
    /// lands nowhere. Then Enter sends `keep!`.
    #[test]
    fn a_cut_stays_with_its_draft_which_waits_for_it_before_it_sends() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "keep!");
        let late = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        press(&mut answering, &asks, &["shift-left"]);
        let Act::Cut(text, cut) = press(&mut answering, &asks, &["ctrl-x"]) else {
            panic!("Ctrl+X cuts");
        };
        assert_eq!(press(&mut answering, &asks, &["tab"]), Act::Changed);
        assert!(!answering.typing("obj_note") && answering.pasting("obj_note"));
        assert_eq!(answering.abandoned(), vec![late.session()]);
        assert!(!answering.paste(late, pasted("late")), "the paste went");
        assert!(!answering.can_send(&asks[0]));
        assert_eq!(press(&mut answering, &asks, &["enter"]), Act::Kept);
        assert!(answering.paste(cut, Some(Pasted::exact(text))));
        assert_eq!(note_text(&answering), "keep!");
        assert!(!answering.pasting("obj_note"));
        assert_eq!(
            press(&mut answering, &asks, &["enter"]),
            Act::Send("obj_note".into())
        );
        assert_eq!(
            answering.answer(&asks[0]).unwrap().note.as_deref(),
            Some("keep!")
        );
    }

    /// `AB`: Ctrl+V at its start while the clipboard is slow, `A` cut, and Ctrl+V again, which the
    /// clipboard answers with `A` while the first paste still waits, after refusing the Cut's
    /// text. What the clipboard answered shows at once, as though it had answered at once: the
    /// refused Cut left `A` selected, and the second paste's `A` replaced it. Then Tab ends the
    /// stretch of typing: the first paste never lands, and Enter sends `AB`, not `AAB`.
    #[test]
    fn pastes_of_a_stretch_that_ended_never_land_though_the_clipboard_answered_them() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "AB");
        press(&mut answering, &asks, &["home"]);
        let first = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        press(&mut answering, &asks, &["shift-right"]);
        let Act::Cut(text, cut) = press(&mut answering, &asks, &["ctrl-x"]) else {
            panic!("Ctrl+X cuts");
        };
        let second = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert!(answering.paste(cut, Some(Pasted::exact(text))));
        assert!(answering.paste(second, pasted("A")));
        assert_eq!(note_text(&answering), "AB");
        assert!(answering.pasting("obj_note"), "the first paste waits");
        assert_eq!(press(&mut answering, &asks, &["tab"]), Act::Changed);
        assert_eq!(answering.abandoned(), vec![first.session()]);
        assert_eq!(note_text(&answering), "AB");
        assert!(!answering.pasting("obj_note"));
        assert!(!answering.paste(second, pasted("A")), "the paste went");
        assert_eq!(
            press(&mut answering, &asks, &["enter"]),
            Act::Send("obj_note".into())
        );
        assert_eq!(
            answering.answer(&asks[0]).unwrap().note.as_deref(),
            Some("AB")
        );
    }

    /// As above, but the clipboard answers the second paste with `A` before the Cut, which shows at
    /// once where the Cut's text went, and the first paste after Tab ends the stretch of typing and
    /// before the next frame asks which stretches ended: the pastes went the moment Tab ended it,
    /// so that answer lands nothing. Once the clipboard refuses the Cut, the second paste's `A`
    /// stands in place of the `A` it left selected. Enter sends `AB`, never `AAB`.
    #[test]
    fn a_paste_answered_after_its_stretch_ended_and_before_the_next_frame_drains_nothing() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "AB");
        press(&mut answering, &asks, &["home"]);
        let first = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        press(&mut answering, &asks, &["shift-right"]);
        let Act::Cut(text, cut) = press(&mut answering, &asks, &["ctrl-x"]) else {
            panic!("Ctrl+X cuts");
        };
        let second = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert!(answering.paste(second, pasted("A")));
        assert_eq!(
            note_text(&answering),
            "AB",
            "what the clipboard answered shows at once"
        );
        assert_eq!(press(&mut answering, &asks, &["tab"]), Act::Changed);
        assert!(answering.pasting("obj_note"), "the Cut's text still waits");
        assert!(!answering.paste(first, pasted("A")), "the first paste went");
        assert_eq!(note_text(&answering), "AB");
        assert!(answering.paste(cut, Some(Pasted::exact(text))));
        assert_eq!(note_text(&answering), "AB");
        assert_eq!(answering.abandoned(), vec![first.session()]);
        assert_eq!(
            press(&mut answering, &asks, &["enter"]),
            Act::Send("obj_note".into())
        );
        assert_eq!(
            answering.answer(&asks[0]).unwrap().note.as_deref(),
            Some("AB")
        );
    }

    /// Nothing committed over no range, as Windows' Japanese input method commits when it cancels
    /// a composition, deletes nothing: the note and what it selects stay. Nothing over a range
    /// that the platform names deletes it.
    #[test]
    fn nothing_committed_over_no_range_deletes_nothing_in_a_note() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "Team");
        press(&mut answering, &asks, &["shift-left", "shift-left"]);
        assert!(!answering.commit_text(None, ""));
        let note = answering.draft("obj_note").unwrap().note.input();
        assert_eq!((note.text(), note.selection()), ("Team", 2..4));
        assert!(answering.commit_text(Some(2..4), ""));
        assert_eq!(note_text(&answering), "Te");
    }

    /// A note full to the byte, with `Z` last, cut while the clipboard is slow, then `!`: it
    /// shows no room while `Z` may come back, and says nothing yet. Refused, `Z` comes back
    /// selected, and `!` goes over it, as it would had the clipboard refused it at once; with
    /// Left first, `!` goes beside `Z`, which has no room once `Z` is back, and the note says so
    /// then. Cuts made from right to left come back in the order of the text, whichever the
    /// clipboard refuses first.
    #[test]
    fn a_cut_settles_room_in_a_full_note_and_cuts_come_back_in_order() {
        let asks = [note_only()];
        for (keys, last, full) in [(&[][..], '!', false), (&["left"][..], 'Z', true)] {
            let mut answering = Answering::default();
            answering.begin(&asks[0]);
            let note = format!("{}Z", "x".repeat(NOTE_BYTES - 1));
            let target = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
            assert!(answering.paste(target, pasted(&note)));
            press(&mut answering, &asks, &["shift-left"]);
            let Act::Cut(text, cut) = press(&mut answering, &asks, &["ctrl-x"]) else {
                panic!("Ctrl+X cuts");
            };
            assert_eq!(text, "Z");
            press(&mut answering, &asks, keys);
            press(&mut answering, &asks, &["!"]);
            let draft = answering.draft("obj_note").unwrap();
            assert_eq!(draft.note.input().len(), NOTE_BYTES - 1, "no room shows");
            assert!(!matches!(&draft.phase, Phase::Failed(_)), "nor is said yet");
            assert!(answering.paste(cut, Some(Pasted::exact(text))));
            let draft = answering.draft("obj_note").unwrap();
            let ended = note_text(&answering);
            assert_eq!(
                (ended.len(), ended.ends_with(last)),
                (NOTE_BYTES, true),
                "{keys:?}"
            );
            assert_eq!(
                matches!(&draft.phase, Phase::Failed(problem) if problem.starts_with("The note is full")),
                full,
                "{keys:?}"
            );
        }

        for order in [[0, 1], [1, 0]] {
            let mut answering = Answering::default();
            answering.begin(&asks[0]);
            type_into(&mut answering, &asks, "abc");
            let cuts: Vec<_> = (0..2)
                .map(|_| {
                    press(&mut answering, &asks, &["shift-left"]);
                    match press(&mut answering, &asks, &["ctrl-x"]) {
                        Act::Cut(text, cut) => (text, cut),
                        act => panic!("Ctrl+X did {act:?}"),
                    }
                })
                .collect();
            assert_eq!(note_text(&answering), "a");
            for index in order {
                let (text, cut) = cuts[index].clone();
                answering.paste(cut, Some(Pasted::exact(text)));
            }
            assert_eq!(note_text(&answering), "abc", "{order:?}");
        }
    }

    #[test]
    fn sizes_read_in_bytes_kib_or_mib() {
        assert_eq!(byte_size(100), "100 B");
        assert_eq!(byte_size(1023), "1023 B");
        assert_eq!(byte_size(1024), "1 KiB");
        assert_eq!(byte_size(128 * 1024), "128 KiB");
        assert_eq!(byte_size(0x0f_ffff), "1024 KiB");
        assert_eq!(byte_size(0x10_0000), "1.0 MiB");
        assert_eq!(byte_size(3 << 20), "3.0 MiB");
    }

    /// X11 stops reading a paste at the limit, and knows only that it was at least that long.
    #[test]
    fn a_paste_cut_at_the_limit_says_it_was_at_least_that_long_and_keeps_the_note() {
        let cut = Pasted::cut(NOTE_BYTES + 1, String::new());
        assert_eq!(
            (cut.len(), cut.size()),
            (NOTE_BYTES + 1, "at least 1.0 MiB".into())
        );
        assert!(cut.into_text().is_empty());
        let whole = Pasted::new("x".repeat(NOTE_BYTES + 1));
        assert_eq!(
            (whole.len(), whole.size()),
            (NOTE_BYTES + 1, "1.0 MiB".into())
        );

        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "kept");
        press(&mut answering, &asks, &["ctrl-a"]);
        let target = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert!(answering.paste(target, Some(Pasted::cut(NOTE_BYTES + 4096, "kept?".into()))));
        let draft = answering.draft("obj_note").unwrap();
        assert!(
            matches!(&draft.phase, Phase::Failed(problem)
                if problem == "Too long to paste: at least 1.0 MiB. A note holds at most 1.0 MiB."),
            "the refused paste said nothing"
        );
        assert_eq!(
            (draft.note.input().text(), draft.note.input().selection()),
            ("kept", 0..4)
        );
    }

    #[test]
    fn leaving_a_board_drops_a_draft_and_its_pending_paste_even_if_the_ask_id_repeats() {
        let mut answering = Answering::default();
        let mut ask = [note_only()];
        answering.install(&ask, (1, 0));
        answering.begin(&ask[0]);
        type_into(&mut answering, &ask, "for the first board");
        let old_paste = paste_target(press(&mut answering, &ask, &["ctrl-v"]));

        assert_eq!(answering.leave_board(), vec![old_paste.session()]);
        ask[0].board = "brd_other".into();
        answering.install(&ask, (1, 0));
        assert_eq!(press(&mut answering, &ask, &["enter"]), Act::Pass);
        answering.begin(&ask[0]);
        let new_paste = paste_target(press(&mut answering, &ask, &["ctrl-v"]));
        assert!(!answering.paste(old_paste, pasted("wrong board")));
        assert!(answering.paste(new_paste, pasted("right board")));
        assert_eq!(
            answering.answer(&ask[0]).unwrap().note.as_deref(),
            Some("right board")
        );
    }

    #[test]
    fn a_parked_answer_keeps_its_text_and_receives_its_own_send_verdict() {
        let mut answering = Answering::default();
        let first = [note_only()];
        answering.install(&first, (1, 0));
        answering.begin(&first[0]);
        type_into(&mut answering, &first, "first board");
        let pending = paste_target(press(&mut answering, &first, &["ctrl-v"]));
        let mut parked = answering.take_drafts();
        assert_eq!(answering.abandoned(), [pending.session()]);

        let mut other = [note_only()];
        other[0].board = "brd_other".into();
        answering.install(&other, (2, 0));
        answering.begin(&other[0]);
        type_into(&mut answering, &other, "second board");
        assert!(Answering::settle_draft(&mut parked, &first[0].id, Err("not sent".into())));
        assert!(!answering.paste(pending, pasted("late paste")));
        assert_eq!(answering.answer(&other[0]).unwrap().note.as_deref(), Some("second board"));

        drop(answering.take_drafts());
        answering.restore_drafts(parked);
        answering.install(&first, (3, 0));
        let draft = answering.draft(&first[0].id).unwrap();
        assert_eq!(draft.note.input().text(), "first board");
        assert!(matches!(&draft.phase, Phase::Failed(problem) if problem == "not sent"));
    }

    #[test]
    fn starting_picks_only_what_the_asker_recommends_and_types_into_an_ask_without_options() {
        let recommended = an_ask(vec![option("now", false), option("later", true)]);
        let mut answering = Answering::default();
        answering.begin(&recommended);
        assert_eq!(
            answering.draft("obj_a").unwrap().picked(&recommended),
            Some(1)
        );
        assert!(answering.composing("obj_a") && !answering.typing("obj_a"));
        let plain = an_ask(vec![option("now", false), option("later", false)]);
        assert_eq!(Draft::start(&plain, (0, 0)).picked(&plain), None);
        let note_only = an_ask(vec![]);
        let mut answering = Answering::default();
        answering.begin(&note_only);
        assert!(answering.typing("obj_a"));
    }

    #[test]
    fn the_answer_is_the_pick_and_the_trimmed_note_and_nothing_when_both_are_empty() {
        let ask = an_ask(vec![option("now", false), option("later", false)]);
        let view = (1, 3);
        let mut draft = Draft::blank(&ask, view);
        assert_eq!(draft.answer(&ask, view), None);
        assert!(!draft.can_send(&ask, view));
        append(&mut draft.note, "  \n ");
        assert_eq!(draft.answer(&ask, view), None, "whitespace is not a note");
        assert!(!draft.can_send(&ask, view));
        append(&mut draft.note, "  go\nnow  ");
        assert!(draft.can_send(&ask, view));
        let note = Answer {
            ask: "obj_a".into(),
            rev: 7,
            option: None,
            note: Some("go\nnow".into()),
            confidence: None,
            epoch: 3,
        };
        assert_eq!(draft.answer(&ask, view), Some(note.clone()));
        draft.select(&ask, 1);
        assert_eq!(
            draft.answer(&ask, view),
            Some(Answer {
                option: Some("later".into()),
                ..note
            })
        );
        // The option left the ask: it is not sent.
        draft.pick = Some("gone".into());
        assert_eq!(draft.answer(&ask, view).unwrap().option, None);
    }

    #[test]
    fn a_draft_in_flight_or_sent_cannot_send_again_and_a_failure_can_retry() {
        let ask = an_ask(vec![option("now", false)]);
        let view = (1, 0);
        let mut draft = Draft::blank(&ask, view);
        draft.select(&ask, 0);
        assert!(draft.can_send(&ask, view) && draft.answer(&ask, view).is_some());
        for phase in [Phase::Sending, Phase::Sent] {
            draft.phase = phase;
            assert!(draft.busy());
            assert!(!draft.can_send(&ask, view) && draft.answer(&ask, view).is_none());
        }
        draft.phase = Phase::Failed("no".into());
        assert!(draft.can_send(&ask, view), "a failed answer sends again");
        draft.toggle(&ask, 0);
        assert!(
            matches!(draft.phase, Phase::Ready),
            "an edit clears the failure"
        );
        assert!(!draft.can_send(&ask, view) && draft.answer(&ask, view).is_none());
    }

    #[test]
    fn stepping_wraps_and_a_click_toggles() {
        let ask = an_ask(vec![
            option("a", false),
            option("b", false),
            option("c", false),
        ]);
        let mut draft = Draft::blank(&ask, (0, 0));
        draft.step(&ask, false);
        assert_eq!(draft.picked(&ask), Some(0));
        draft.step(&ask, true);
        assert_eq!(draft.picked(&ask), Some(2));
        draft.step(&ask, false);
        assert_eq!(draft.picked(&ask), Some(0));
        draft.toggle(&ask, 0);
        assert_eq!(draft.picked(&ask), None);
        draft.step(&ask, true);
        assert_eq!(draft.picked(&ask), Some(2));
        draft.toggle(&ask, 9);
        draft.select(&ask, 9);
        assert_eq!(draft.picked(&ask), Some(2));
        let empty = an_ask(vec![]);
        let mut draft = Draft::blank(&empty, (0, 0));
        draft.step(&empty, false);
        assert_eq!(draft.pick, None);
    }

    #[test]
    fn note_keys_type_text_move_the_caret_and_leave_other_chords_to_the_platform() {
        let key = |text: &'static str| note_key(&Note::default(), &typed(text));
        // Chords are never text, and only the field's are the note's.
        for chord in ["cmd-q", "ctrl-enter", "cmd-shift-n", "ctrl-alt-v", "ctrl-h"] {
            assert_eq!(key(chord), NoteKey::Ignored, "{chord}");
        }
        for paste in ["ctrl-v", "cmd-v", "ctrl-shift-v"] {
            assert_eq!(key(paste), NoteKey::Paste, "{paste}");
        }
        assert_eq!(key("enter"), NoteKey::Send);
        assert_eq!(key("escape"), NoteKey::Leave);
        assert_eq!(key("tab"), NoteKey::Leave);
        for moves in ["up", "down", "left", "home", "delete", "ctrl-a"] {
            assert!(matches!(key(moves), NoteKey::Edit(_)), "{moves}");
        }
        assert_eq!(key("f5"), NoteKey::Ignored);
        // A printable key the platform gave no character for is not guessed at.
        assert_eq!(key("q"), NoteKey::Ignored);
        // A control character is not text.
        assert_eq!(
            note_key(&Note::default(), &types("a", "\u{1}", false)),
            NoteKey::Ignored
        );

        // A key that types changes nothing itself: the platform commits its text.
        let mut note = Note::default();
        for stroke in [
            types("a", "a", false),
            types("a", "A", true),
            types("space", " ", false),
            types("é", "é", false),
        ] {
            assert_eq!(note_key(&note, &stroke), NoteKey::Input);
        }
        assert!(note.input().text().is_empty());
        assert_eq!(note_key(&note, &typed("shift-enter")), NoteKey::Newline);
        append(&mut note, "aé");
        assert_eq!(
            note_key(&note, &typed("backspace")),
            NoteKey::Edit(Edit::Erase(To::Left))
        );
        assert_eq!(
            note_key(&note, &typed("shift-right")),
            NoteKey::Edit(Edit::Move(To::Right, true))
        );
        assert_eq!(note_key(&note, &typed("ctrl-c")), NoteKey::Kept);
        note.text.input.select(1..3);
        assert_eq!(note_key(&note, &typed("ctrl-c")), NoteKey::Copy);
        assert_eq!(note_key(&note, &typed("ctrl-x")), NoteKey::Cut);
    }

    #[test]
    fn a_note_types_what_the_platform_commits_for_altgr_and_a_dead_key() {
        for keys in altgr_and_dead_keys() {
            let asks = [note_only()];
            let mut answering = Answering::default();
            answering.begin(&asks[0]);
            for (event, commits) in keys {
                let act = answering.key(&asks, &typed_key(&event), false);
                answering.key_up(&event.keystroke);
                // Only a key that the answers take goes no further.
                if matches!(act, Act::Pass | Act::Kept | Act::Input)
                    && let Some(text) = commits
                {
                    assert!(answering.commit_text(None, text));
                }
            }
            assert_eq!(answering.typing_note().map(TextInput::text), Some("@€ñ"));
        }
        // A control character is no text the note takes.
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        assert!(!answering.commit_text(None, "\r"));
        assert_eq!(answering.typing_note().map(TextInput::text), Some(""));
    }

    /// AltGr on Windows as GPUI reports it: Ctrl and Alt down, the character it types, and, as
    /// `prefer`, the mark that prefers the key as text.
    fn altgr(key: &str, text: &str, prefer: bool) -> KeyDownEvent {
        KeyDownEvent {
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
            prefer_character_input: prefer,
        }
    }

    #[test]
    fn altgr_types_its_character_into_a_note_and_only_gpuis_mark_makes_ctrl_alt_text() {
        let event = altgr("e", "€", true);
        let typed = typed_key(&event);
        let m = typed.modifiers;
        assert_eq!(
            (m.control, m.alt, m.shift, typed.key.as_str()),
            (false, true, false, "e")
        );
        assert_eq!(typed.key_char.as_deref(), Some("€"));
        let mut shifted = altgr("e", "Ë", true);
        shifted.keystroke.modifiers.shift = true;
        assert!(typed_key(&shifted).modifiers.shift);
        // Ctrl+Alt+1 types "1" on X11 without the mark, a control character is no text, and Cmd
        // is always a chord: each stays as it came, and so does a key typed alone.
        let mut cmd = altgr("e", "€", true);
        cmd.keystroke.modifiers.platform = true;
        let plain = KeyDownEvent {
            native_key_code: None,
            keystroke: types("a", "a", false),
            is_held: false,
            prefer_character_input: false,
        };
        for event in [
            altgr("1", "1", false),
            altgr("enter", "\r", true),
            cmd,
            plain,
        ] {
            assert!(
                matches!(typed_key(&event), Cow::Borrowed(stroke) if *stroke == event.keystroke),
                "{event:?}"
            );
        }

        let asks = [badge()];
        let mut answering = Answering::default();
        answering.install(&asks, (1, 0));
        answering.begin(&asks[0]);
        press(&mut answering, &asks, &["tab"]);
        let raw = altgr("e", "€", true);
        assert_eq!(answering.key(&asks, &raw.keystroke, false), Act::Kept);
        answering.key_up(&raw.keystroke);
        // AltGr+V and AltGr+Q type "@" on German layouts: text, not a paste.
        for (key, text) in [("e", "€"), ("v", "@"), ("q", "@")] {
            let event = altgr(key, text, true);
            assert_eq!(answering.key(&asks, &typed_key(&event), false), Act::Input);
            answering.key_up(&event.keystroke);
            assert!(answering.commit_text(None, text));
        }
        assert_eq!(
            answering.draft("obj_badge").unwrap().note.input().text(),
            "€@@"
        );
    }

    #[test]
    fn an_ask_that_leaves_gives_its_keys_to_no_other_ask() {
        let both = [ship(), badge()];
        let mut answering = Answering::default();
        answering.install(&both, (1, 0));
        // The badge's note is typed into, then the user highlights the ship and answers it.
        answering.begin(&both[1]);
        press(&mut answering, &both, &["tab"]);
        type_into(&mut answering, &both, "badge");
        answering.highlight(Some("obj_ship"));
        assert_eq!(answering.keys(), &Keys::Browse);
        assert_eq!(press(&mut answering, &both, &["enter"]), Act::Pass);
        answering.begin(&both[0]);
        press(&mut answering, &both, &["tab"]);
        type_into(&mut answering, &both, "ship");

        // The host cancels the ship mid-note, and the badge's row takes its place.
        let left = [badge()];
        answering.install(&left, (1, 0));
        answering.highlight(Some("obj_badge"));
        assert_eq!(answering.keys(), &Keys::Orphaned);
        for key in [
            " ", "p", "q", "h", "a", "1", "tab", "enter", "ctrl-v", "space",
        ] {
            assert_eq!(press(&mut answering, &left, &[key]), Act::Kept, "{key}");
        }
        // Tab, the note's way back to the options, is not a way out: `A` and Enter after it still
        // answer nothing.
        assert_eq!(
            press(&mut answering, &left, &["tab", "a", "enter"]),
            Act::Kept
        );
        assert_eq!(answering.keys(), &Keys::Orphaned);
        let draft = answering.draft("obj_badge").unwrap();
        assert_eq!(draft.note.input().text(), "badge");
        assert!(matches!(draft.phase, Phase::Ready));
        // Esc gives the keys back to the drawer, and only `A` gives them to the badge.
        assert_eq!(press(&mut answering, &left, &["escape"]), Act::Changed);
        assert_eq!(answering.keys(), &Keys::Browse);
        assert_eq!(press(&mut answering, &left, &["enter"]), Act::Pass);
        answering.begin(&left[0]);
        assert_eq!(
            press(&mut answering, &left, &["enter"]),
            Act::Send("obj_badge".into())
        );

        // An answer being chosen, not typed, that leaves hands back the keys at once.
        let mut answering = Answering::default();
        answering.install(&both, (1, 0));
        answering.begin(&both[1]);
        answering.begin(&both[0]);
        answering.install(&left, (1, 0));
        answering.highlight(Some("obj_badge"));
        assert_eq!(answering.keys(), &Keys::Browse);
        assert_eq!(press(&mut answering, &left, &["enter"]), Act::Pass);
        assert_eq!(press(&mut answering, &left, &["2"]), Act::Pass);

        // The board shows an answer before the host's reply to it is read: its note is done with.
        let mut answering = Answering::default();
        answering.install(&both, (1, 0));
        answering.begin(&both[0]);
        press(&mut answering, &both, &["tab"]);
        type_into(&mut answering, &both, "ship");
        assert_eq!(press(&mut answering, &both, &["enter"]), Act::Send("obj_ship".into()));
        answering.sending("obj_ship", Task::ready(()));
        answering.install(&left, (1, 0));
        assert_eq!(answering.keys(), &Keys::Browse);
    }

    #[test]
    fn a_question_that_changed_is_reviewed_before_its_answer_goes_with_the_new_revision() {
        let first = [ship()];
        // The host rewords the question and keeps its option IDs.
        let asks = [Ask {
            rev: 8,
            question: "Cancel shipment?".into(),
            ..ship()
        }];
        let changed = &asks[0];
        let mut answering = Answering::default();
        answering.begin(&first[0]);
        answering.install(&asks, (1, 0));
        assert_eq!(answering.review(changed), Some(Review::Changed));
        assert!(!answering.can_send(changed));
        assert_eq!(answering.answer(changed), None);
        // A held Enter does nothing; Enter reviews and sends nothing; the next Enter sends.
        assert_eq!(answering.key(&asks, &typed("enter"), true), Act::Kept);
        assert_eq!(press(&mut answering, &asks, &["enter"]), Act::Changed);
        assert_eq!(answering.review(changed), None);
        assert_eq!(answering.key(&asks, &typed("enter"), true), Act::Kept);
        assert_eq!(
            press(&mut answering, &asks, &["enter"]),
            Act::Send("obj_ship".into())
        );
        assert_eq!(
            answering.answer(changed),
            Some(Answer {
                ask: "obj_ship".into(),
                rev: 8,
                option: Some("now".into()),
                note: None,
                confidence: None,
                epoch: 0,
            })
        );

        // X11 reports each repeat of a held Enter as a press of its own. Until Enter comes up, or
        // the window loses the keyboard, which takes its release, none of them is a press: one
        // held Enter only reviews.
        let enter = typed("enter");
        let releases: [fn(&mut Answering, &Keystroke); 2] = [
            Answering::key_up,
            |answering: &mut Answering, _: &Keystroke| answering.blur(),
        ];
        for release in releases {
            let mut answering = Answering::default();
            answering.begin(&first[0]);
            answering.install(&asks, (1, 0));
            assert_eq!(answering.key(&asks, &enter, false), Act::Changed);
            for _ in 0..20 {
                assert_eq!(answering.key(&asks, &enter, false), Act::Kept);
            }
            assert_eq!(answering.review(changed), None);
            release(&mut answering, &enter);
            assert_eq!(
                answering.key(&asks, &enter, false),
                Act::Send("obj_ship".into())
            );
        }

        // So does a note's Enter, and the Answer button, after a failure too.
        let mut answering = Answering::default();
        answering.begin(&first[0]);
        press(&mut answering, &first, &["tab"]);
        type_into(&mut answering, &first, "go");
        answering.settle("obj_ship", Err("The ask changed on the host.".into()));
        answering.install(&asks, (1, 0));
        assert_eq!(press(&mut answering, &asks, &["enter"]), Act::Changed);
        assert!(matches!(
            answering.draft("obj_ship").unwrap().phase,
            Phase::Ready
        ));
        assert_eq!(answering.confirm(changed), Act::Send("obj_ship".into()));
    }

    #[test]
    fn an_answer_picked_on_a_tile_is_reviewed_once_its_question_changes_but_not_once_it_moves() {
        let first = [ship()];
        let mut answering = Answering { place: Place::Tile, ..Default::default() };
        answering.click_option(&first[0], 1);
        // Dragging the tile, or resizing it to read it whole, is a revision of the same question.
        let moved = [Ask {
            rev: 8,
            frame: Some(easl_desktop::Frame { x: 40., y: 0., w: 460., h: 400. }),
            ..ship()
        }];
        answering.install(&moved, (0, 0));
        assert_eq!(answering.review(&moved[0]), None);
        assert_eq!(answering.answer(&moved[0]).map(|answer| answer.rev), Some(8));

        // The host swaps what the options say, and keeps their IDs.
        let mut options = moved[0].options.clone();
        let (now, later) = (options[0].label.clone(), options[1].label.clone());
        (options[0].label, options[1].label) = (later, now);
        let changed = [Ask { rev: 9, options, ..moved[0].clone() }];
        answering.install(&changed, (0, 0));
        assert_eq!(answering.review(&changed[0]), Some(Review::Changed));
        assert_eq!(answering.answer(&changed[0]), None);
        assert_eq!(answering.confirm(&changed[0]), Act::Changed, "the first press only keeps it");
        assert_eq!(answering.confirm(&changed[0]), Act::Send("obj_ship".into()));
        assert_eq!(answering.answer(&changed[0]).map(|answer| answer.rev), Some(9));
    }

    #[test]
    fn a_confidence_goes_only_once_said_and_only_to_a_question_that_asks_for_it() {
        let asks = [Ask { ask_confidence: true, ..ship() }];
        let mut answering = Answering::default();
        answering.click_option(&asks[0], 0);
        assert_eq!(answering.answer(&asks[0]).unwrap().confidence, None, "never said");
        // The first key moves it from the middle, where the slider shows it.
        press(&mut answering, &asks, &["right", "right"]);
        assert_eq!(answering.answer(&asks[0]).unwrap().confidence, Some(70));
        press(&mut answering, &asks, &["right"; 6]);
        assert_eq!(answering.answer(&asks[0]).unwrap().confidence, Some(100));
        press(&mut answering, &asks, &["left"; 12]);
        assert_eq!(answering.answer(&asks[0]).unwrap().confidence, Some(0));
        answering.set_confidence(&asks[0], Some(0.837));
        assert_eq!(answering.answer(&asks[0]).unwrap().confidence, Some(85));
        answering.set_confidence(&asks[0], None);
        assert_eq!(answering.answer(&asks[0]).unwrap().confidence, None, "taken back");

        // One said before the question stopped asking, which the host would refuse, stays behind.
        answering.set_confidence(&asks[0], Some(0.5));
        let plain = [ship()];
        answering.install(&plain, (0, 0));
        answering.confirm(&plain[0]);
        assert_eq!(answering.answer(&plain[0]).unwrap().confidence, None);
        assert_eq!(press(&mut answering, &plain, &["left"]), Act::Pass, "the arrow pans the board");
    }

    #[test]
    fn a_dismissal_the_host_refuses_leaves_the_answer_and_one_the_board_lost_can_be_made_again() {
        let asks = [ship()];
        let mut answering = Answering::default();
        answering.install(&asks, (1, 0));
        answering.click_option(&asks[0], 1);
        answering.dismissing(&asks[0], Task::ready(()));
        assert_eq!(answering.keys(), &Keys::Browse);
        assert!(!answering.can_send(&asks[0]), "one write at a time");
        answering.settle("obj_ship", Err("Not sent".into()));
        assert!(!answering.draft("obj_ship").unwrap().dismissed());
        assert_eq!(answering.answer(&asks[0]).unwrap().option.as_deref(), Some("later"));

        answering.dismissing(&asks[0], Task::ready(()));
        answering.settle("obj_ship", Ok(()));
        // Until the board shows it gone, it stays dismissed.
        answering.install(&asks, (1, 0));
        assert!(answering.draft("obj_ship").unwrap().busy());
        // A board restored from an older copy shows it open.
        answering.install(&asks, (1, 1));
        let draft = answering.draft("obj_ship").unwrap();
        assert!(!draft.busy() && !draft.dismissed());
        assert_eq!(answering.review(&asks[0]), Some(Review::Reread), "nothing was answered");
    }

    #[test]
    fn keys_typed_into_a_tile_stop_with_its_selection_and_the_drawer_does_not_take_them() {
        let asks = [note_only(), badge()];
        let mut answering = Answering { place: Place::Tile, ..Default::default() };
        answering.click_note(&asks[0]);
        type_into(&mut answering, &asks, "go");
        // The drawer's highlight is on another row.
        answering.highlight(Some("obj_badge"));
        assert!(answering.typing_at("obj_note", Place::Tile) && !answering.typing_at("obj_note", Place::Panel));
        assert!(!answering.follow_selection(Some("obj_note")));
        assert!(answering.follow_selection(Some("obj_terminal")));
        assert_eq!(answering.keys(), &Keys::Browse);
        assert_eq!(note_text(&answering), "go");

        // Its question closes while its note has the keys: they do nothing until a press elsewhere.
        answering.click_note(&asks[0]);
        answering.install(&asks[1..], (0, 0));
        assert_eq!(press(&mut answering, &asks[1..], &["q"]), Act::Kept);
        assert!(!answering.follow_selection(None));
        assert_eq!(press(&mut answering, &asks[1..], &["q"]), Act::Kept);
        assert!(answering.leave_tile(None));
        assert_eq!(press(&mut answering, &asks[1..], &["q"]), Act::Pass);
    }

    #[test]
    fn an_answer_sent_from_an_earlier_link_or_opening_that_the_board_shows_open_can_go_again() {
        let asks = [ship()];
        let open = &asks[0];
        let mut answering = Answering::default();
        answering.install(&asks, (1, 0));
        answering.begin(open);
        assert_eq!(
            press(&mut answering, &asks, &["enter"]),
            Act::Send("obj_ship".into())
        );
        answering.sending("obj_ship", Task::ready(()));
        assert!(answering.settle("obj_ship", Ok(())));
        assert_eq!(answering.keys(), &Keys::Browse);
        // The same opening's snapshots are not the board after the answer until it is gone.
        answering.install(&asks, (1, 0));
        assert!(matches!(
            answering.draft("obj_ship").unwrap().phase,
            Phase::Sent
        ));
        answering.begin(open);
        assert_eq!(answering.keys(), &Keys::Browse, "a sent answer is final");
        // The host closed the board and opened it again, on the same link, and has the ask open:
        // the answer never reached the board that it opened. It goes again once reviewed.
        answering.install(&asks, (1, 2));
        assert!(matches!(
            answering.draft("obj_ship").unwrap().phase,
            Phase::Ready
        ));
        assert_eq!(answering.review(open), Some(Review::Unrecorded));
        assert!(!answering.can_send(open));
        answering.begin(open);
        assert_eq!(press(&mut answering, &asks, &["enter"]), Act::Changed);
        assert_eq!(
            press(&mut answering, &asks, &["enter"]),
            Act::Send("obj_ship".into())
        );
        assert_eq!(answering.answer(open).unwrap().epoch, 2);
        // So with a later link's board.
        answering.sending("obj_ship", Task::ready(()));
        answering.settle("obj_ship", Ok(()));
        answering.install(&asks, (1, 2));
        assert!(answering.draft("obj_ship").unwrap().busy());
        answering.install(&asks, (2, 0));
        assert_eq!(answering.review(open), Some(Review::Unrecorded));
        answering.begin(open);
        assert_eq!(answering.confirm(open), Act::Changed);
        assert!(answering.can_send(open));
        // One that a later link shows gone leaves with its ask.
        press(&mut answering, &asks, &["enter"]);
        answering.sending("obj_ship", Task::ready(()));
        answering.settle("obj_ship", Ok(()));
        answering.install(&[], (3, 0));
        assert!(answering.draft("obj_ship").is_none());
    }

    #[test]
    fn an_answer_goes_only_to_the_opening_of_the_board_that_it_was_composed_or_kept_in() {
        let first = [ship()];
        let mut answering = Answering::default();
        answering.install(&first, (1, 0));
        answering.begin(&first[0]);
        press(&mut answering, &first, &["tab"]);
        type_into(&mut answering, &first, "for shipping only");
        // The host closes the board and opens it again on the same link, restored with another
        // question of the same ID and revision.
        let replaced = [Ask {
            question: "Cancel the release instead?".into(),
            ..ship()
        }];
        let ask = &replaced[0];
        assert_eq!(ask.rev, first[0].rev);
        answering.install(&replaced, (1, 2));
        assert_eq!(answering.review(ask), Some(Review::Changed));
        assert!(!answering.can_send(ask) && answering.answer(ask).is_none());
        // Enter in the note only keeps the answer for the question as it is now, in this opening.
        assert_eq!(press(&mut answering, &replaced, &["enter"]), Act::Changed);
        assert_eq!(answering.review(ask), None);
        assert_eq!(
            press(&mut answering, &replaced, &["enter"]),
            Act::Send("obj_ship".into())
        );
        assert_eq!(
            answering.answer(ask),
            Some(Answer {
                ask: "obj_ship".into(),
                rev: 7,
                option: Some("now".into()),
                note: Some("for shipping only".into()),
                confidence: None,
                epoch: 2,
            })
        );

        // The same question, in a later opening or over a later link, is reviewed all the same: an
        // answer never takes an opening that it was not composed or kept in.
        for later in [(1, 2), (2, 0)] {
            let mut answering = Answering::default();
            answering.install(&first, (1, 0));
            answering.begin(&first[0]);
            answering.install(&first, later);
            assert_eq!(answering.review(&first[0]), Some(Review::Reread));
            assert_eq!(answering.answer(&first[0]), None);
            assert_eq!(answering.key(&first, &typed("enter"), true), Act::Kept);
            assert_eq!(press(&mut answering, &first, &["enter"]), Act::Changed);
            assert_eq!(answering.answer(&first[0]).unwrap().epoch, later.1);
            // Snapshots of the same opening ask for nothing more.
            answering.install(&first, later);
            assert_eq!(
                press(&mut answering, &first, &["enter"]),
                Act::Send("obj_ship".into())
            );
        }
    }

    #[test]
    fn esc_leaves_a_note_on_its_way_which_goes_on() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "waiting");
        assert_eq!(
            press(&mut answering, &asks, &["enter"]),
            Act::Send("obj_note".into())
        );
        answering.sending("obj_note", Task::ready(()));
        // The note is final: its keys type nothing, and send nothing, and the platform commits
        // nothing to it.
        for key in ["a", "q", "enter", "backspace", "ctrl-v"] {
            assert_eq!(press(&mut answering, &asks, &[key]), Act::Kept, "{key}");
        }
        assert!(!answering.commit_text(None, "a"));
        assert!(answering.typing_note().is_none());
        // Esc leaves it; then Esc and `q` are the drawer's and the viewer's.
        assert_eq!(press(&mut answering, &asks, &["escape"]), Act::Changed);
        assert!(answering.composing("obj_note") && !answering.typing("obj_note"));
        assert_eq!(press(&mut answering, &asks, &["escape"]), Act::Pass);
        assert_eq!(press(&mut answering, &asks, &["q"]), Act::Pass);
        let draft = answering.draft("obj_note").unwrap();
        assert!(matches!(draft.phase, Phase::Sending));
        assert_eq!(draft.note.input().text(), "waiting");
    }

    #[test]
    fn a_paste_lands_only_in_the_note_and_stretch_of_typing_that_asked_for_it() {
        let asks = [note_only(), badge()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        let first = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert!(answering.paste(first, pasted("one ")));
        assert_eq!(note_text(&answering), "one ");

        // Esc leaves the note before the clipboard answers: the paste is dropped, and so it is
        // when the note types again, which is another stretch of typing.
        let late = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        press(&mut answering, &asks, &["escape"]);
        assert!(!answering.pasting("obj_note"));
        assert!(!answering.paste(late, pasted("late")));
        press(&mut answering, &asks, &["tab"]);
        assert!(answering.typing("obj_note"));
        assert!(!answering.paste(late, pasted("late")));
        assert_eq!(note_text(&answering), "one ");

        // Nor does one land after the highlight moves, the ask leaves, or the note is sent.
        let moved = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        answering.highlight(Some("obj_badge"));
        answering.begin(&asks[1]);
        assert!(!answering.paste(moved, pasted("moved")));
        answering.click_note(&asks[0]);
        let sent = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        answering.sending("obj_note", Task::ready(()));
        assert!(!answering.paste(sent, pasted("sent")));
        answering.settle("obj_note", Err("no".into()));
        let gone = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        answering.install(&[badge()], (1, 0));
        assert!(!answering.paste(gone, pasted("gone")));
        assert_eq!(answering.keys(), &Keys::Orphaned);
    }

    #[test]
    fn pastes_land_where_they_were_asked_for_and_the_note_waits_for_them() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "A");
        let first = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        let second = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        type_into(&mut answering, &asks, "B");
        // Until its pastes land, the note is not whole: Enter and the Answer button send nothing.
        assert!(answering.pasting("obj_note") && !answering.can_send(&asks[0]));
        assert_eq!(press(&mut answering, &asks, &["enter"]), Act::Kept);
        assert_eq!(answering.confirm(&asks[0]), Act::Kept);
        // The clipboard answers the second paste first.
        assert!(answering.paste(second, pasted("[2]")));
        assert!(answering.pasting("obj_note"));
        assert!(answering.paste(first, pasted("[1]\r\n")));
        assert_eq!(note_text(&answering), "A[1]\n[2]B");
        assert!(!answering.pasting("obj_note") && answering.can_send(&asks[0]));
        assert_eq!(
            press(&mut answering, &asks, &["enter"]),
            Act::Send("obj_note".into())
        );

        // Backspace after pastes still to come takes what they bring, then what is typed before
        // them, as it would had they landed at once. A paste that brings nothing is no longer
        // waited for.
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "ab");
        let late = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        let empty = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        press(&mut answering, &asks, &["backspace", "backspace"]);
        type_into(&mut answering, &asks, "c");
        assert_eq!(note_text(&answering), "c");
        assert!(answering.paste(empty, None));
        assert!(answering.pasting("obj_note"));
        assert!(answering.paste(late, pasted("[P]")));
        assert_eq!(note_text(&answering), "ab[c");
        assert!(!answering.pasting("obj_note"));
    }

    #[test]
    fn a_note_knows_where_its_words_are_however_it_is_typed_pasted_and_erased() {
        // Every way a note changes, against the trim of its whole text, with pastes that bring
        // long runs of whitespace, which Backspace skips whole and must still find words around.
        let long = " ".repeat(GAP + 3);
        let pieces = [
            String::new(),
            " ".into(),
            "\n".into(),
            "a".into(),
            "é".into(),
            " b ".into(),
            "\t\t".into(),
            long.clone(),
            format!("{long}x{long}"),
            format!("y\n{long}"),
            format!("{long}\r\nz\u{3000}{long}"),
        ];
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as usize
        };
        let boundaries = |note: &Note| -> Vec<usize> {
            let text = note.input().text();
            let starts = text.char_indices().map(|(index, _)| index);
            starts.chain([text.len()]).collect()
        };
        for _ in 0..24 {
            let mut note = Note::default();
            for _ in 0..40 {
                let places = boundaries(&note);
                let (a, b) = (places[next(places.len())], places[next(places.len())]);
                let range = a.min(b)..a.max(b);
                let text = &mut note.text;
                match next(3) {
                    0 => {
                        let typed = pieces[next(7)].replace("\r\n", "\n");
                        let at = Some(Kept::new(range.start..range.start));
                        note.waiting.type_text(text, at, &typed);
                    }
                    1 if next(2) == 0 => {
                        let before = places.iter().rev().find(|&&at| at < range.end);
                        let at = Some(Kept::new(before.copied().unwrap_or(0)..range.end));
                        note.waiting.type_text(text, at, "");
                    }
                    1 => {
                        note.waiting.type_text(text, Some(Kept::new(range)), "");
                    }
                    _ => {
                        let pasted = Pasted::new(pieces[next(pieces.len())].clone());
                        text.input.select(range);
                        let paste = note.waiting.paste(text);
                        note.waiting.came(text, paste, Some(pasted), &mut []);
                    }
                }
                let text = note.input().text();
                assert!(!text.contains('\r'));
                assert_eq!(note.words(), text.trim());
                assert_eq!(note.has_words(), !text.trim().is_empty());
                assert!(
                    note.text
                        .gaps
                        .windows(2)
                        .all(|pair| pair[0].end <= pair[1].start)
                );
                for gap in &note.text.gaps {
                    assert!(gap.start < gap.end);
                    assert!(text[gap.clone()].chars().all(char::is_whitespace));
                }
            }
        }
    }

    #[test]
    fn the_pastes_of_a_stretch_of_typing_that_ended_are_given_up_once() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        let first = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        // While the note types in the same stretch, its pastes stand.
        assert!(answering.abandoned().is_empty());
        press(&mut answering, &asks, &["escape"]);
        assert!(!answering.pasting("obj_note"));
        assert_eq!(answering.abandoned(), vec![first.session()]);
        assert!(answering.abandoned().is_empty());
        // The next stretch's paste reads the clipboard for itself, and nothing the first brings
        // lands in it.
        press(&mut answering, &asks, &["tab"]);
        let next = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert_ne!(next.session(), first.session());
        assert!(!answering.paste(first, pasted("old")));
        assert!(answering.pasting("obj_note"));
        assert!(answering.paste(next, pasted("new")));
        assert_eq!(note_text(&answering), "new");
    }

    #[test]
    fn a_click_on_the_note_starts_an_answer_that_types_into_it() {
        let asks = [
            note_only(),
            named("obj_both", vec![option("yes", false), option("no", false)]),
        ];
        let mut answering = Answering::default();
        answering.click_note(&asks[0]);
        assert!(answering.typing("obj_note"));
        type_into(&mut answering, &asks, "named");
        assert_eq!(
            press(&mut answering, &asks, &["enter"]),
            Act::Send("obj_note".into())
        );
        // On an ask with options, the note alone is the answer, with no option picked for it.
        answering.highlight(Some("obj_both"));
        answering.click_note(&asks[1]);
        assert!(answering.typing("obj_both"));
        type_into(&mut answering, &asks, "maybe");
        assert_eq!(
            answering.answer(&asks[1]),
            Some(Answer {
                ask: "obj_both".into(),
                rev: 7,
                option: None,
                note: Some("maybe".into()),
                confidence: None,
                epoch: 0,
            })
        );
        // A click on an option keeps the note typing; Esc then chooses.
        answering.click_option(&asks[1], 1);
        assert!(answering.typing("obj_both"));
        press(&mut answering, &asks, &["escape"]);
        assert!(answering.composing("obj_both") && !answering.typing("obj_both"));
    }

    #[test]
    fn while_options_are_chosen_every_digit_is_the_answers_so_none_zooms() {
        let asks = [badge(), note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        for digit in ["3", "4", "9"] {
            assert_eq!(press(&mut answering, &asks, &[digit]), Act::Kept);
            assert_eq!(
                answering.draft("obj_badge").unwrap().picked(&asks[0]),
                Some(1),
                "{digit}"
            );
        }
        press(&mut answering, &asks, &["1"]);
        assert_eq!(
            answering.draft("obj_badge").unwrap().picked(&asks[0]),
            Some(0)
        );
        // `0` picks no option, a chord is not a pick, and an ask without options leaves its
        // digits to the board.
        assert_eq!(press(&mut answering, &asks, &["0"]), Act::Pass);
        assert_eq!(answering.key(&asks, &typed("shift-3"), false), Act::Pass);
        answering.highlight(Some("obj_note"));
        answering.begin(&asks[1]);
        press(&mut answering, &asks, &["escape"]);
        assert!(answering.composing("obj_note"));
        assert_eq!(press(&mut answering, &asks, &["3"]), Act::Pass);
    }

    #[test]
    fn a_host_refusal_is_put_in_the_users_words() {
        let server = |code: &str, message: &str| TransportError::Server {
            code: code.into(),
            message: message.into(),
        };
        let closed = |status: &str| {
            explain(&server(
                "invalid_params",
                &format!(
                    "question obj_a is {status}: only archived, keep, and archiveAfter can change"
                ),
            ))
        };
        for status in ["answered", "cancelled", "expired"] {
            assert_eq!(closed(status), format!("Already {status}"));
        }
        assert!(explain(&server("conflict", "rev mismatch")).contains("Changed"));
        assert!(explain(&server("not_found", "object obj_a")).contains("Gone"));
        assert!(
            explain(&server(
                "invalid_params",
                "answer.option \"x\" is not an option"
            ))
            .contains("answer.option \"x\" is not an option")
        );
        assert!(explain(&server("unavailable", "app not running")).contains("(unavailable)"));
        assert!(
            explain(&server("too_large", "obj_a would be 41943200 bytes")).contains("too large")
        );
        assert!(explain(&TransportError::Unsent).contains("Not sent"));
        assert!(explain(&TransportError::Unconfirmed).contains("may not have arrived"));
    }

    /// The review of the answer path pasted 40 MiB four times and pressed Enter: the window's
    /// thread copied all of it. A note holds at most [`NOTE_BYTES`]. A paste that would take it past
    /// them lands nowhere, its text let go as it was read but for the start of its first line that
    /// a field of one line takes, and the draft says so; a key that would does nothing, and says
    /// so. Enter sends the note as it stands.
    #[test]
    fn a_note_holds_at_most_its_limit_and_says_so_when_a_paste_or_a_key_would_pass_it() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "kept");
        let huge = Pasted::new("a".repeat(40 << 20));
        assert_eq!(
            (huge.len(), huge.text.capacity()),
            (40 << 20, crate::text_input::LINE_BYTES)
        );
        for _ in 0..4 {
            let target = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
            assert!(answering.paste(target, Some(huge.clone())));
        }
        let draft = answering.draft("obj_note").unwrap();
        assert_eq!(draft.note.input().text(), "kept");
        assert!(
            matches!(&draft.phase, Phase::Failed(problem)
                if problem == "Too long to paste: 40.0 MiB. A note holds at most 1.0 MiB."),
            "the refused paste said nothing"
        );
        assert!(answering.can_send(&asks[0]));
        assert_eq!(
            answering.answer(&asks[0]).unwrap().note.as_deref(),
            Some("kept")
        );

        // A paste that fills the note lands, and clears the notice; the next key does not.
        let fill = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert!(answering.paste(fill, pasted(&"b".repeat(NOTE_BYTES - 4))));
        let draft = answering.draft("obj_note").unwrap();
        assert_eq!(draft.note.input().len(), NOTE_BYTES);
        assert!(matches!(draft.phase, Phase::Ready));
        assert_eq!(press(&mut answering, &asks, &["x"]), Act::Changed);
        assert_eq!(press(&mut answering, &asks, &["shift-enter"]), Act::Changed);
        let draft = answering.draft("obj_note").unwrap();
        assert_eq!(draft.note.input().len(), NOTE_BYTES);
        assert!(
            matches!(&draft.phase, Phase::Failed(problem) if problem.starts_with("The note is full")),
            "the refused key said nothing"
        );
        // Backspace makes room again.
        press(&mut answering, &asks, &["backspace", "x"]);
        let note = &answering.draft("obj_note").unwrap().note;
        assert_eq!(
            (note.input().len(), note.input().text().ends_with("bx")),
            (NOTE_BYTES, true)
        );
        assert_eq!(
            press(&mut answering, &asks, &["enter"]),
            Act::Send("obj_note".into())
        );
    }

    #[test]
    fn a_key_that_opened_a_dialog_does_nothing_until_it_comes_up() {
        let mut answering = Answering::default();
        let (slash, i) = (types("/", "/", false), types("i", "i", false));
        // `/` opens Find. X11 repeats it as presses of its own, which do nothing at all, until it
        // comes up; then `/` is a press again, and types itself.
        assert!(!answering.held(&slash, false));
        answering.latch();
        for _ in 0..20 {
            assert!(answering.latched(&slash) && answering.held(&slash, false));
        }
        assert!(!answering.latched(&i));
        answering.key_up(&i);
        assert!(answering.latched(&slash));
        answering.key_up(&slash);
        assert!(!answering.latched(&slash) && !answering.held(&slash, false));
        // A key held down that opened nothing repeats, and is not latched: Find types its repeats.
        assert!(answering.held(&slash, false) && !answering.latched(&slash));
        answering.key_up(&slash);
        // Another key's press ends the latch too: only the key pressed last repeats.
        assert!(!answering.held(&i, false));
        answering.latch();
        assert!(answering.latched(&i));
        assert!(!answering.held(&typed("escape"), false));
        assert!(!answering.latched(&i) && !answering.held(&i, false));
    }

    #[test]
    fn a_press_once_the_window_has_the_keyboard_back_acts() {
        // `/` opens Find, `i` the inspector, and the window loses the keyboard with the key down.
        // Let go in the other window, the key comes up there, and the window gets the keyboard back
        // without its release: its next press, queued right behind the keyboard's return, as when
        // the window's thread was busy, still acts, and its repeats do too, as Find's typing does.
        let mut answering = Answering::default();
        for key in [types("/", "/", false), types("i", "i", false)] {
            assert!(!answering.held(&key, false));
            answering.latch();
            for _ in 0..5 {
                assert!(answering.latched(&key) && answering.held(&key, false));
            }
            answering.blur();
            assert!(!answering.latched(&key) && !answering.held(&key, false));
            assert!(!answering.latched(&key) && answering.held(&key, false));
            answering.key_up(&key);
        }
    }

    /// As the review found it: a paste past what a note holds is refused while `Q`, a paste asked
    /// for after it that the clipboard answered first, shows already. The note keeps `Q`, and the
    /// draft says why the first paste did not land.
    #[test]
    fn a_paste_refused_after_another_landed_still_says_why() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        let huge = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        let small = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert!(answering.paste(small, pasted("Q")));
        assert_eq!(
            note_text(&answering),
            "Q",
            "what the clipboard answered shows at once, though the paste before it waits"
        );
        assert!(answering.paste(huge, pasted(&"a".repeat(NOTE_BYTES + 1))));
        let draft = answering.draft("obj_note").unwrap();
        assert_eq!(draft.note.input().text(), "Q");
        assert!(
            matches!(&draft.phase, Phase::Failed(problem)
                if problem == "Too long to paste: 1.0 MiB. A note holds at most 1.0 MiB."),
            "the refusal went unsaid"
        );
    }

    /// As the review found it: `one\rX\ntwo`, cut and pasted back, lost its `\r`. A paste makes
    /// only a Windows line break, `\r\n`, the note's `\n`; a `\r` on its own stays. A Cut's text
    /// comes back exactly as it was.
    #[test]
    fn a_paste_keeps_a_lone_carriage_return_and_a_cuts_text_comes_back_exactly() {
        assert_eq!(Pasted::new("one\rX\ntwo".into()).into_text(), "one\rX\ntwo");
        assert_eq!(Pasted::new("a\r\nb\rc\r".into()).into_text(), "a\nb\rc\r");
        assert_eq!(Pasted::exact("a\r\nb".into()).into_text(), "a\r\nb");
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        let target = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert!(answering.paste(target, pasted("one\rX\ntwo")));
        let Act::Cut(text, cut) = press(&mut answering, &asks, &["ctrl-a", "ctrl-x"]) else {
            panic!("Ctrl+X cuts");
        };
        assert_eq!((text.as_str(), note_text(&answering)), ("one\rX\ntwo", ""));
        // The clipboard took it, and a paste brings it back.
        answering.paste(cut, None);
        let target = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert!(answering.paste(target, pasted(&text)));
        assert_eq!(note_text(&answering), "one\rX\ntwo");
    }

    #[test]
    fn a_normalized_first_line_keeps_its_literal_carriage_return() {
        assert_eq!(Pasted::new("A\r\nB".into()).into_line(), "A");
        assert_eq!(Pasted::new("A\r\r\nB".into()).into_line(), "A\r");
        assert_eq!(text_input::one_line("A\r\nB"), "A");
        assert_eq!(text_input::one_line("A\r\r\nB"), "A\r");

        let oversized = format!("A\r\r\n{}", "B".repeat(NOTE_BYTES));
        let paste = Pasted::new(oversized);
        assert!(paste.len() > NOTE_BYTES);
        assert_eq!(paste.into_line(), "A\r");
    }

    /// As the review found it, with a paste between: `ab` typed, Ctrl+V at its end, whose answer
    /// is slow, then Ctrl+A and Ctrl+V over all of it, answered with `P`. The second replaced all
    /// that the first could bring, so the first waits no more: Enter sends at once, and the
    /// first's late answer lands nowhere.
    #[test]
    fn a_note_never_waits_for_a_paste_that_a_later_paste_replaced() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "ab");
        let stalled = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        let paste = paste_target(press(&mut answering, &asks, &["ctrl-a", "ctrl-v"]));
        assert!(answering.paste(paste, pasted("P")));
        assert_eq!(note_text(&answering), "P");
        assert!(!answering.pasting("obj_note") && answering.can_send(&asks[0]));
        assert!(!answering.paste(stalled, pasted("late")));
        assert_eq!(note_text(&answering), "P");
        assert_eq!(
            press(&mut answering, &asks, &["enter"]),
            Act::Send("obj_note".into())
        );
    }

    /// As the review found it (r10): a paste of a line break and then 1 MiB, more than a note
    /// holds. A paste that long keeps only its start, its first line, which is empty here, and the
    /// note took it as one that brought nothing, saying nothing. Too long is too long, whatever
    /// its first line: the note says so, and stays as it was.
    #[test]
    fn a_paste_too_long_for_a_note_says_so_though_its_first_line_is_empty() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "keep");
        let target = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        let paste = Pasted::new(format!("\n{}", "B".repeat(NOTE_BYTES)));
        assert_eq!(paste.clone().into_line(), "");
        assert!(answering.paste(target, Some(paste)));
        assert_eq!(note_text(&answering), "keep");
        let draft = answering.draft("obj_note").unwrap();
        assert!(
            matches!(&draft.phase, Phase::Failed(problem) if problem.starts_with("Too long to paste: 1.0 MiB"))
        );
    }

    /// As the review found it (r10): an answer's note let go of what an input method composed, so
    /// a commit that names part of it, as Windows' and macOS' input methods name what they
    /// convert, went over the note's own text, and what it composed around that went. The note
    /// keeps what is composed and shows it, a commit over part of it commits all of it, and a
    /// paste that lands while it is composed moves it as it moves the caret. A cancel commits
    /// nothing and leaves the note as it was.
    #[test]
    fn a_note_keeps_what_an_input_method_composes_until_it_commits() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "ab");
        assert!(answering.mark_text(None, "かな", None));
        let draft = answering.draft("obj_note").unwrap();
        let composition = answering.composition();
        assert_eq!(composition.visible(draft.note.input()), "abかな");
        assert_eq!(composition.range(draft.note.input()), Some(2..4));
        assert!(answering.commit_text(Some(3..4), "奈"));
        assert_eq!(note_text(&answering), "abか奈");
        assert!(answering.composition().is_empty());

        let target = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert!(answering.mark_text(None, "た", None));
        assert!(answering.paste(target, pasted("P")));
        let draft = answering.draft("obj_note").unwrap();
        assert_eq!(
            answering.composition().visible(draft.note.input()),
            "abか奈Pた"
        );
        assert!(answering.commit_text(None, ""));
        assert_eq!(note_text(&answering), "abか奈P");
        assert!(answering.composition().is_empty());
    }
}
