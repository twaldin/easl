//! The answers that the user composes for open asks, where the keys that compose them go, and
//! what each key does. Nothing here touches the link: the viewer sends an [`Answer`] only when the
//! user confirms a draft, with Enter or the Answer button.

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
    /// What the drawer says of it, in a line short enough not to wrap.
    pub fn notice(self) -> &'static str {
        match self {
            Self::Changed => "Question updated — review before sending",
            Self::Reread => "Board reloaded — review before sending",
            Self::Unrecorded => "Not recorded — review before sending again",
        }
    }
}

/// One ask's answer in progress: the option picked and a note, for the question as the board
/// showed it when the user started it, or last kept it.
pub(crate) struct Draft {
    /// The picked option's ID. An option that has left the ask counts as none.
    pick: Option<String>,
    pub note: Note,
    /// The question as the user answered it. The answer goes with its revision, so the host
    /// refuses the answer if the question has changed since; and a draft whose question the board
    /// shows otherwise waits for the user to review it.
    basis: Ask,
    /// The view that showed `basis`: the answer goes in its opening of the board, over its link,
    /// and nowhere else. A draft that a later view shows waits for review.
    view: View,
    /// The host recorded the answer from `view`, and a later view shows the ask open.
    unrecorded: bool,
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
            basis: ask.clone(),
            view,
            unrecorded: false,
            phase: Phase::Ready,
            task: None,
        }
    }

    /// Sending or sent: nothing more can be written to it or sent from it.
    pub fn busy(&self) -> bool {
        matches!(self.phase, Phase::Sending | Phase::Sent)
    }

    /// Why the draft waits for review, when `view` shows its question as `ask`: the question is
    /// not the one the user answered, or the board has been read anew since.
    pub fn review(&self, ask: &Ask, view: View) -> Option<Review> {
        if self.busy() {
            None
        } else if self.basis != *ask {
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

    /// Types `text` at the end of the note, unless it would take the note past [`NOTE_BYTES`]:
    /// then nothing changes, and the draft says so.
    fn type_text(&mut self, text: &str) {
        if self.note.fits(text.len()) {
            self.note.push_str(text);
            self.edited();
        } else {
            self.phase = Phase::Failed(format!(
                "The note is full: it holds at most {}.",
                byte_size(NOTE_BYTES)
            ));
        }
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
    /// so the drawer can ask on every frame.
    pub fn can_send(&self, ask: &Ask, view: View) -> bool {
        !self.busy()
            && self.review(ask, view).is_none()
            && (self.picked(ask).is_some() || self.note.has_words())
    }

    /// What sending this draft would write, if it can be sent: the option and the trimmed note,
    /// left out if it is empty, in the opening of the board that it was composed in.
    pub fn answer(&self, ask: &Ask, view: View) -> Option<Answer> {
        self.can_send(ask, view).then(|| Answer {
            ask: ask.id.clone(),
            rev: self.basis.rev,
            option: self.picked(ask).map(|index| ask.options[index].id.clone()),
            note: self.note.has_words().then(|| self.note.words().to_owned()),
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
        ..0x10_0000 => format!("{} KiB", (bytes + 512) / 1024),
        _ => format!("{:.1} MiB", bytes as f64 / f64::from(0x10_0000)),
    }
}

/// A note's text, and where its words start and end: what lies between is the answer's note, and a
/// note without words is none. Kept as the note changes, so that neither the drawer on every frame
/// nor Enter reads the whole of a long paste, and a paste's own text is read off the UI thread
/// ([`Pasted::new`]).
#[derive(Default)]
pub(crate) struct Note {
    text: String,
    /// The first character that is not whitespace, and the end of the last one.
    words: Option<(usize, usize)>,
    /// Whitespace runs of at least [`GAP`] bytes that pastes brought, in order. Typing never adds
    /// one, and they need not be whole: one may run on past its end, as typed whitespace does.
    gaps: Vec<Range<usize>>,
}

impl Note {
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether `more` bytes fit in the note after what it holds.
    fn fits(&self, more: usize) -> bool {
        self.text.len() + more <= NOTE_BYTES
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// It has more than whitespace.
    pub fn has_words(&self) -> bool {
        self.words.is_some()
    }

    /// The note without its leading and trailing whitespace.
    pub fn words(&self) -> &str {
        self.words.map_or("", |(start, end)| &self.text[start..end])
    }

    /// Typed text, at the end.
    fn push_str(&mut self, text: &str) {
        let at = self.text.len();
        self.text.push_str(text);
        if let Some((first, end)) = words_in(text) {
            self.words = Some((self.words.map_or(at + first, |(start, _)| start), at + end));
        }
    }

    /// Backspace: takes the last character.
    fn pop(&mut self) -> Option<char> {
        let c = self.text.pop()?;
        let len = self.text.len();
        if let Some(gap) = self.gaps.last_mut()
            && gap.end > len
        {
            gap.end = len;
            if gap.start == gap.end {
                self.gaps.pop();
            }
        }
        if let Some((start, end)) = self.words
            && end > len
        {
            // The last word lost its last character. The first is never the one that goes, unless
            // it was the only one.
            self.words = (start < len)
                .then(|| self.last_word_end(len))
                .flatten()
                .map(|end| (start, end));
        }
        Some(c)
    }

    /// The end of the last character before `end` that is not whitespace. The gaps a paste brought
    /// are skipped whole, so this reads at most what lies between them.
    fn last_word_end(&self, mut end: usize) -> Option<usize> {
        let mut gaps = &self.gaps[..self.gaps.partition_point(|gap| gap.start < end)];
        loop {
            let floor = gaps.last().map_or(0, |gap| gap.end.min(end));
            if let Some((index, c)) = self.text[floor..end]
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

    /// A paste's text lands at `at`, a place in the note between characters.
    fn insert(&mut self, at: usize, pasted: Pasted) {
        let Pasted {
            text, words, gaps, ..
        } = pasted;
        if self.text.is_empty() {
            *self = Self { text, words, gaps };
            return;
        }
        let length = text.len();
        self.text.insert_str(at, &text);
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
            .extend(gaps.into_iter().map(|gap| gap.start + at..gap.end + at));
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

/// The first character of `text` that is not whitespace, and the end of the last.
fn words_in(text: &str) -> Option<(usize, usize)> {
    let first = text.find(|c: char| !c.is_whitespace())?;
    let (last, c) = text
        .char_indices()
        .rev()
        .find(|(_, c)| !c.is_whitespace())?;
    Some((first, last + c.len_utf8()))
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
    /// `text` without its `\r`, so that a Windows line break is the note's `\n`, and where its
    /// words and its long runs of whitespace are. Text longer than a note holds is let go here,
    /// off the UI thread, which only says that it was too long.
    pub fn new(mut text: String) -> Self {
        if text.contains('\r') {
            text.retain(|c| c != '\r');
        }
        let len = text.len();
        if len > NOTE_BYTES {
            drop(text);
            return Self {
                text: String::new(),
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

    /// A paste refused after reading `len` bytes, without counting any remaining text.
    pub fn cut(len: usize) -> Self {
        Self {
            text: String::new(),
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

    /// Its text: none if it was longer than a note holds.
    pub fn into_text(self) -> String {
        self.text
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

/// The paste that the clipboard's text goes to: [`Answering::paste`] places it in the note that
/// asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PasteTarget {
    id: u64,
    /// The stretch of typing that asked for it.
    session: u64,
}

impl PasteTarget {
    /// The stretch of typing that asked for the paste: a read of the clipboard for it serves no
    /// other.
    pub fn session(self) -> u64 {
        self.session
    }
}

/// A paste that waits for the clipboard, in the note that was typing when it was asked for.
struct Paste {
    id: u64,
    /// The stretch of typing that asked for it. It lands only while that stretch lasts.
    session: u64,
    /// Where in the note its text goes: after what was there when it was asked for, and the text
    /// of the pastes asked for before it, and before what was typed or pasted since.
    at: usize,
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
    /// A key that may type into the note: it goes on to the platform, which commits the text it
    /// types, if any, to [`Answering::commit_text`].
    Input,
}

/// The drafts, by ask, and where the keys that compose them go.
#[derive(Default)]
pub(crate) struct Answering {
    drafts: HashMap<String, Draft>,
    keys: Keys,
    /// The last [`Keys::Compose`] session.
    sessions: u64,
    /// The pastes that wait for the clipboard, in the order they were asked for. Those of a
    /// stretch of typing that has ended never land.
    pastes: Vec<Paste>,
    /// The last paste's ID.
    pasted: u64,
    /// The key that went down last and has not come up since, as [`Keystroke::key`] names it: a
    /// press of it now repeats it. X11 reports a held key's repeats as presses of their own, and
    /// only its release tells them apart. Only the key pressed last repeats.
    down: Option<String>,
    /// That key's press opened or closed a dialog, which its repeats must not reach.
    latched: bool,
    /// The view of the board as it shows now: answers started now are composed in it.
    view: View,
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

    /// Keys type into `ask`'s note.
    pub fn typing(&self, ask: &str) -> bool {
        matches!(&self.keys, Keys::Compose { ask: id, typing: true, .. } if id == ask)
    }

    /// The note that keys type into, unless it is on its way: where the platform commits text.
    pub fn typing_note(&self) -> Option<&str> {
        let Keys::Compose {
            ask, typing: true, ..
        } = &self.keys
        else {
            return None;
        };
        self.drafts
            .get(ask)
            .filter(|draft| !draft.busy())
            .map(|draft| draft.note.as_str())
    }

    /// Text the platform commits while keys type into a note that is not on its way: what a key
    /// typed, AltGr's character and the one a dead key composes with the next key among them, or
    /// an input method's. Returns whether what shows changed.
    pub fn commit_text(&mut self, text: &str) -> bool {
        if text.is_empty() || text.chars().any(char::is_control) {
            return false;
        }
        let Keys::Compose {
            ask, typing: true, ..
        } = &self.keys
        else {
            return false;
        };
        match self.drafts.get_mut(ask) {
            Some(draft) if !draft.busy() => {
                draft.type_text(text);
                true
            }
            _ => false,
        }
    }

    /// A paste into `ask`'s note waits for the clipboard: the note is not whole until it lands.
    pub fn pasting(&self, ask: &str) -> bool {
        match &self.keys {
            Keys::Compose {
                ask: id,
                typing: true,
                session,
            } if id == ask => self.pastes.iter().any(|paste| paste.session == *session),
            _ => false,
        }
    }

    /// Whether Enter or the Answer button would send `ask`'s draft now: it can be sent, and no
    /// paste into its note is still to come. Cheap enough for every frame.
    pub fn can_send(&self, ask: &Ask) -> bool {
        self.drafts
            .get(&ask.id)
            .is_some_and(|draft| draft.can_send(ask, self.view))
            && !self.pasting(&ask.id)
    }

    /// What sending `ask`'s draft would write, if it can be sent: in the opening of the board
    /// that shows now, the one that it was composed or reviewed in.
    pub fn answer(&self, ask: &Ask) -> Option<Answer> {
        self.drafts.get(&ask.id)?.answer(ask, self.view)
    }

    fn compose(&mut self, ask: &str, typing: bool) {
        self.keys = Keys::Compose {
            ask: ask.to_owned(),
            typing,
            session: self.stretch(),
        };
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
                self.keys = Keys::Browse;
            }
        }
    }

    /// Enter, or the Answer button: sends `ask`'s answer. If the draft waits for review, because
    /// the board shows its question otherwise, or anew, since the user composed it, it sends
    /// nothing: it takes the answer as reviewed for the question as it is now, in the opening of
    /// the board that shows now, which the next Enter or click sends. A note that waits for a
    /// paste waits to be sent too.
    pub fn confirm(&mut self, ask: &Ask) -> Act {
        let pasting = self.pasting(&ask.id);
        let view = self.view;
        let Some(draft) = self.drafts.get_mut(&ask.id).filter(|draft| !draft.busy()) else {
            return Act::Kept;
        };
        if draft.review(ask, view).is_some() {
            draft.keep(ask, view);
            return Act::Changed;
        }
        if !pasting && draft.can_send(ask, view) {
            Act::Send(ask.id.clone())
        } else {
            Act::Kept
        }
    }

    /// `ask`'s answer is on its way, from the view it was composed in, and `task` waits for the
    /// host's reply.
    pub fn sending(&mut self, ask: &str, task: Task<()>) {
        if let Some(draft) = self.drafts.get_mut(ask) {
            draft.phase = Phase::Sending;
            draft.task = Some(task);
        }
    }

    /// The host's verdict on `ask`'s answer, or why it went unsent. A recorded answer hands the
    /// keys back to the drawer. Returns whether the draft is still there to show it.
    pub fn settle(&mut self, ask: &str, outcome: Result<(), String>) -> bool {
        let Some(draft) = self.drafts.get_mut(ask) else {
            return false;
        };
        draft.task = None;
        draft.phase = match outcome {
            Ok(()) => Phase::Sent,
            Err(problem) => Phase::Failed(problem),
        };
        if matches!(draft.phase, Phase::Sent) && self.composing(ask) {
            self.keys = Keys::Browse;
        }
        true
    }

    /// The highlight moved to `cursor`: an answer keeps the keys only on its own row.
    pub fn highlight(&mut self, cursor: Option<&str>) {
        if let Keys::Compose { ask, .. } = &self.keys
            && cursor != Some(ask.as_str())
        {
            self.keys = Keys::Browse;
        }
    }

    /// The drawer closed, or the user clicked a row: the keys go back to the drawer.
    pub fn release(&mut self) {
        self.keys = Keys::Browse;
    }

    pub fn leave_board(&mut self) -> Option<u64> {
        self.release();
        self.drafts.clear();
        self.abandoned()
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
        self.drafts
            .retain(|id, _| asks.iter().any(|ask| &ask.id == id));
        if let Keys::Compose { ask, typing, .. } = &self.keys
            && !self.drafts.contains_key(ask)
        {
            self.keys = if *typing {
                Keys::Orphaned
            } else {
                Keys::Browse
            };
        }
        for draft in self.drafts.values_mut() {
            if matches!(draft.phase, Phase::Sent) && draft.view < view {
                draft.phase = Phase::Ready;
                draft.unrecorded = true;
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
            return match note_key(&mut draft.note, stroke) {
                NoteKey::Edited => {
                    draft.edited();
                    // Backspace can take what was typed before a paste still to come, whose text
                    // then goes where the note now ends.
                    let end = draft.note.len();
                    for paste in &mut self.pastes {
                        paste.at = paste.at.min(end);
                    }
                    Act::Changed
                }
                NoteKey::Leave => {
                    self.compose(&id, false);
                    Act::Changed
                }
                NoteKey::Paste => {
                    self.pastes.retain(|paste| paste.session == session);
                    self.pasted += 1;
                    self.pastes.push(Paste {
                        id: self.pasted,
                        session,
                        at: draft.note.len(),
                    });
                    Act::Paste(PasteTarget {
                        id: self.pasted,
                        session,
                    })
                }
                NoteKey::Send if held => Act::Kept,
                NoteKey::Send => self.confirm(ask),
                NoteKey::Newline => {
                    draft.type_text("\n");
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

    /// The clipboard answered the paste `target` asked for, with `pasted`, or with nothing. The
    /// text goes where the paste was asked for in its note, if the keys still type into that note
    /// in the same stretch of typing; then the note no longer waits for it either way. Returns
    /// whether what shows changed.
    pub fn paste(&mut self, target: PasteTarget, pasted: Option<Pasted>) -> bool {
        let Some(index) = self.pastes.iter().position(|paste| paste.id == target.id) else {
            return false;
        };
        let paste = self.pastes.remove(index);
        let Keys::Compose {
            ask,
            typing: true,
            session,
        } = &self.keys
        else {
            return false;
        };
        if *session != paste.session {
            return false;
        }
        let Some(draft) = self.drafts.get_mut(ask).filter(|draft| !draft.busy()) else {
            return false;
        };
        let Some(pasted) = pasted else {
            return true;
        };
        let length = pasted.len();
        if !draft.note.fits(length) {
            // It lands nowhere, and the note says why.
            draft.phase = Phase::Failed(format!(
                "Too long to paste: {}. A note holds at most {}.",
                pasted.size(),
                byte_size(NOTE_BYTES)
            ));
            return true;
        }
        draft.note.insert(paste.at, pasted);
        draft.edited();
        // The pastes asked for after it go after its text.
        for later in &mut self.pastes[index..] {
            later.at += length;
        }
        true
    }

    /// The stretch of typing whose pastes wait for the clipboard, once it has ended: they never
    /// land, and are given up, so that the read they wait for can stop at once. Each stretch is
    /// given up once.
    pub fn abandoned(&mut self) -> Option<u64> {
        let session = self.pastes.first()?.session;
        if matches!(&self.keys, Keys::Compose { typing: true, session: typing, .. } if *typing == session)
        {
            return None;
        }
        self.pastes.clear();
        Some(session)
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
    /// It changed the text.
    Edited,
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

/// What `stroke` does to `note`. Control and Command chords are never text: only paste is theirs,
/// and the rest stay with the platform.
fn note_key(note: &mut Note, stroke: &Keystroke) -> NoteKey {
    let modifiers = stroke.modifiers;
    if modifiers.control || modifiers.platform {
        return if stroke.key == "v" && !modifiers.alt {
            NoteKey::Paste
        } else {
            NoteKey::Ignored
        };
    }
    if leaves_note(stroke) {
        return NoteKey::Leave;
    }
    match stroke.key.as_str() {
        "enter" if modifiers.shift => NoteKey::Newline,
        "enter" => NoteKey::Send,
        "backspace" if note.pop().is_some() => NoteKey::Edited,
        "backspace" => NoteKey::Ignored,
        _ => match stroke.key_char.as_deref() {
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
                Some(status) => format!("Already {status}: the host closed this ask first."),
                None => format!("The host refused this answer: {message}"),
            },
            "conflict" => "The ask changed on the host. Look again, then answer.".into(),
            "not_found" => "This ask is gone from the host.".into(),
            "too_large" => {
                "Too large for the host to keep: nothing was recorded. Shorten the note, then answer again.".into()
            }
            _ => format!("The host refused this answer ({code}): {message}"),
        },
        TransportError::Unsent => "Not connected: nothing was sent. Reconnect, then answer again.".into(),
        TransportError::Unconfirmed => {
            "The connection ended before the host replied. Reconnect and check whether the ask is still open.".into()
        }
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
                    .is_some_and(|text| answering.commit_text(text));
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
            assert!(answering.commit_text(&c));
        }
    }

    #[test]
    fn leaving_a_board_drops_a_draft_and_its_pending_paste_even_if_the_ask_id_repeats() {
        let mut answering = Answering::default();
        let mut ask = [note_only()];
        answering.install(&ask, (1, 0));
        answering.begin(&ask[0]);
        type_into(&mut answering, &ask, "for the first board");
        let old_paste = paste_target(press(&mut answering, &ask, &["ctrl-v"]));

        assert_eq!(answering.leave_board(), Some(old_paste.session()));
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
        draft.note.push_str("  \n ");
        assert_eq!(draft.answer(&ask, view), None, "whitespace is not a note");
        assert!(!draft.can_send(&ask, view));
        draft.note.push_str("  go\nnow  ");
        assert!(draft.can_send(&ask, view));
        let note = Answer {
            ask: "obj_a".into(),
            rev: 7,
            option: None,
            note: Some("go\nnow".into()),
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
    fn note_keys_type_text_and_leave_chords_to_the_platform() {
        let key = |text: &'static str| note_key(&mut Note::default(), &typed(text));
        // Chords are never text, and only paste is the note's.
        for chord in [
            "ctrl-a",
            "cmd-q",
            "ctrl-enter",
            "cmd-shift-n",
            "ctrl-alt-v",
            "ctrl-h",
        ] {
            assert_eq!(key(chord), NoteKey::Ignored, "{chord}");
        }
        for paste in ["ctrl-v", "cmd-v", "ctrl-shift-v"] {
            assert_eq!(key(paste), NoteKey::Paste, "{paste}");
        }
        assert_eq!(key("enter"), NoteKey::Send);
        assert_eq!(key("escape"), NoteKey::Leave);
        assert_eq!(key("tab"), NoteKey::Leave);
        for untyped in ["up", "down", "left", "home", "f5", "delete"] {
            assert_eq!(key(untyped), NoteKey::Ignored, "{untyped}");
        }
        // A printable key the platform gave no character for is not guessed at.
        assert_eq!(key("q"), NoteKey::Ignored);
        // A control character is not text.
        assert_eq!(
            note_key(&mut Note::default(), &types("a", "\u{1}", false)),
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
            assert_eq!(note_key(&mut note, &stroke), NoteKey::Input);
        }
        assert!(note.as_str().is_empty());
        assert_eq!(note_key(&mut note, &typed("shift-enter")), NoteKey::Newline);
        note.push_str("aé");
        assert_eq!(note_key(&mut note, &typed("backspace")), NoteKey::Edited);
        assert_eq!(note.as_str(), "a");
        let mut empty = Note::default();
        assert_eq!(note_key(&mut empty, &typed("backspace")), NoteKey::Ignored);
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
                    assert!(answering.commit_text(text));
                }
            }
            assert_eq!(answering.typing_note(), Some("@€ñ"));
        }
        // A control character is no text the note takes.
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        assert!(!answering.commit_text("\r"));
        assert_eq!(answering.typing_note(), Some(""));
    }

    /// AltGr on Windows as GPUI reports it: Ctrl and Alt down, the character it types, and, as
    /// `prefer`, the mark that prefers the key as text.
    fn altgr(key: &str, text: &str, prefer: bool) -> KeyDownEvent {
        KeyDownEvent {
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
            assert!(answering.commit_text(text));
        }
        assert_eq!(answering.draft("obj_badge").unwrap().note.as_str(), "€@@");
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
        assert_eq!(draft.note.as_str(), "badge");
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
        assert!(!answering.commit_text("a"));
        assert_eq!(answering.typing_note(), None);
        // Esc leaves it; then Esc and `q` are the drawer's and the viewer's.
        assert_eq!(press(&mut answering, &asks, &["escape"]), Act::Changed);
        assert!(answering.composing("obj_note") && !answering.typing("obj_note"));
        assert_eq!(press(&mut answering, &asks, &["escape"]), Act::Pass);
        assert_eq!(press(&mut answering, &asks, &["q"]), Act::Pass);
        let draft = answering.draft("obj_note").unwrap();
        assert!(matches!(draft.phase, Phase::Sending));
        assert_eq!(draft.note.as_str(), "waiting");
    }

    #[test]
    fn a_paste_lands_only_in_the_note_and_stretch_of_typing_that_asked_for_it() {
        let asks = [note_only(), badge()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        let first = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert!(answering.paste(first, pasted("one ")));
        assert_eq!(answering.draft("obj_note").unwrap().note.as_str(), "one ");

        // Esc leaves the note before the clipboard answers: the paste is dropped, and so it is
        // when the note types again, which is another stretch of typing.
        let late = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        press(&mut answering, &asks, &["escape"]);
        assert!(!answering.pasting("obj_note"));
        assert!(!answering.paste(late, pasted("late")));
        press(&mut answering, &asks, &["tab"]);
        assert!(answering.typing("obj_note"));
        assert!(!answering.paste(late, pasted("late")));
        assert_eq!(answering.draft("obj_note").unwrap().note.as_str(), "one ");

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
        assert_eq!(
            answering.draft("obj_note").unwrap().note.as_str(),
            "A[1]\n[2]B"
        );
        assert!(!answering.pasting("obj_note") && answering.can_send(&asks[0]));
        assert_eq!(
            press(&mut answering, &asks, &["enter"]),
            Act::Send("obj_note".into())
        );

        // Backspace can take what was typed before a paste still to come, which then lands where
        // the note ends, before what is typed after it. A paste that brings nothing is no longer
        // waited for.
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "ab");
        let late = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        let empty = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        press(&mut answering, &asks, &["backspace", "backspace"]);
        type_into(&mut answering, &asks, "c");
        assert!(answering.paste(empty, None));
        assert!(answering.pasting("obj_note"));
        assert!(answering.paste(late, pasted("[P]")));
        assert_eq!(answering.draft("obj_note").unwrap().note.as_str(), "[P]c");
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
        for _ in 0..24 {
            let mut note = Note::default();
            for _ in 0..40 {
                match next(3) {
                    0 => note.push_str(&pieces[next(7)]),
                    1 => {
                        for _ in 0..if next(2) == 0 { 1 } else { next(3 * GAP) } {
                            note.pop();
                        }
                    }
                    _ => {
                        let text = note.as_str();
                        let places: Vec<_> = text
                            .char_indices()
                            .map(|(index, _)| index)
                            .chain([text.len()])
                            .collect();
                        let at = places[next(places.len())];
                        note.insert(at, Pasted::new(pieces[next(pieces.len())].clone()));
                    }
                }
                let text = note.as_str();
                assert!(!text.contains('\r'));
                assert_eq!(note.words(), text.trim());
                assert_eq!(note.has_words(), !text.trim().is_empty());
                assert!(
                    note.gaps
                        .windows(2)
                        .all(|pair| pair[0].end <= pair[1].start)
                );
                for gap in &note.gaps {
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
        assert_eq!(answering.abandoned(), None);
        press(&mut answering, &asks, &["escape"]);
        assert!(!answering.pasting("obj_note"));
        assert_eq!(answering.abandoned(), Some(first.session()));
        assert_eq!(answering.abandoned(), None);
        // The next stretch's paste reads the clipboard for itself, and nothing the first brings
        // lands in it.
        press(&mut answering, &asks, &["tab"]);
        let next = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
        assert_ne!(next.session(), first.session());
        assert!(!answering.paste(first, pasted("old")));
        assert!(answering.pasting("obj_note"));
        assert!(answering.paste(next, pasted("new")));
        assert_eq!(answering.draft("obj_note").unwrap().note.as_str(), "new");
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
            assert_eq!(
                closed(status),
                format!("Already {status}: the host closed this ask first.")
            );
        }
        assert!(explain(&server("conflict", "rev mismatch")).contains("changed"));
        assert!(explain(&server("not_found", "object obj_a")).contains("gone"));
        assert!(
            explain(&server(
                "invalid_params",
                "answer.option \"x\" is not an option"
            ))
            .contains("answer.option \"x\" is not an option")
        );
        assert!(explain(&server("unavailable", "app not running")).contains("(unavailable)"));
        assert!(
            explain(&server("too_large", "obj_a would be 41943200 bytes")).contains("Too large")
        );
        assert!(explain(&TransportError::Unsent).contains("nothing was sent"));
        assert!(explain(&TransportError::Unconfirmed).contains("before the host replied"));
    }

    /// The review of the answer path pasted 40 MiB four times and pressed Enter: the window's
    /// thread copied all of it. A note holds at most [`NOTE_BYTES`]. A paste that would take it past
    /// them lands nowhere, its text let go as it was read, and the draft says so; a key that would
    /// does nothing, and says so. Enter sends the note as it stands.
    #[test]
    fn a_note_holds_at_most_its_limit_and_says_so_when_a_paste_or_a_key_would_pass_it() {
        let asks = [note_only()];
        let mut answering = Answering::default();
        answering.begin(&asks[0]);
        type_into(&mut answering, &asks, "kept");
        let huge = Pasted::new("a".repeat(40 << 20));
        assert_eq!((huge.len(), huge.text.capacity()), (40 << 20, 0));
        for _ in 0..4 {
            let target = paste_target(press(&mut answering, &asks, &["ctrl-v"]));
            assert!(answering.paste(target, Some(huge.clone())));
        }
        let draft = answering.draft("obj_note").unwrap();
        assert_eq!(draft.note.as_str(), "kept");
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
        assert_eq!(draft.note.len(), NOTE_BYTES);
        assert!(matches!(draft.phase, Phase::Ready));
        assert_eq!(press(&mut answering, &asks, &["x"]), Act::Changed);
        assert_eq!(press(&mut answering, &asks, &["shift-enter"]), Act::Changed);
        let draft = answering.draft("obj_note").unwrap();
        assert_eq!(draft.note.len(), NOTE_BYTES);
        assert!(
            matches!(&draft.phase, Phase::Failed(problem) if problem.starts_with("The note is full")),
            "the refused key said nothing"
        );
        // Backspace makes room again.
        press(&mut answering, &asks, &["backspace", "x"]);
        let note = &answering.draft("obj_note").unwrap().note;
        assert_eq!(
            (note.len(), note.as_str().ends_with("bx")),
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
}
