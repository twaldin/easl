//! Find: a palette over the board that lists the objects whose title, kind, ID, group, agent, or
//! text holds what is typed, best first, and jumps to the one chosen.

use super::{ChromeTextSize, LIST_ROW, SavedInput, Selection, Viewer, chrome_heading, editable, field, focus, list_row, modal, nav_history, no_rows, short_line};
use super::canvas_edit::CodeCreation;
use super::content_links::{explicit_file_line, resolved};
use crate::answering::Pasted;
use crate::clipboard;
use crate::palette::{MUTED, rgb};
use crate::text_input::{Commit, Composition, Edit, Key, LINE, TextInput, Waiting};
use easl_desktop::{
    Ask, Asked, BoardObject, Camera, CodeLocation, EditAction, Frame, Kind, Scene, TransportError,
};
use gpui::{
    AnyElement, Context, Div, Keystroke, MouseButton, MouseDownEvent, ScrollStrategy,
    UniformListScrollHandle, Window, div, prelude::*, uniform_list,
};
use std::collections::HashMap;
use std::ops::{Range, RangeInclusive};

/// The most matches Find lists: plenty to choose from. It lays out only the rows in view.
const ROWS: usize = 50;
/// The gap under each row.
const ROW_GAP: f32 = 4.;
/// The most height of the rows' list, which scrolls.
const LIST_HEIGHT: f32 = 336.;
/// The most of a row's line under its title that it puts together, in bytes: more than it shows.
const DETAIL_BYTES: usize = 400;
/// How many rows the list shows whole: as far as Page Up and Page Down move the cursor.
const PAGE: usize = (LIST_HEIGHT / (LIST_ROW + ROW_GAP)) as usize;


/// What Find matches an object by, folded by `fold`: its title, and the rest of what it says but the
/// titles of the groups it is a member of, which it matches by those groups' own entries, and a
/// question's asker and model, which it matches by `Find::askers`, so that each group's title and
/// each terminal's name and model is held once however many objects share it.
struct Entry {
    title: String,
    text: String,
    /// The groups it is a member of, every one, as a range of `Find::groups`.
    groups: Range<u32>,
    /// A question's asker and its terminal's model, by their indices in `Find::askers`.
    asked: [Option<u32>; 2],
}

/// An object that matches, by its index among the scene's objects, and the line of its body that
/// its row shows.
struct Found {
    index: usize,
    line: Option<usize>,
}

/// Each asker and model that the scene's questions name, folded, once however many name it.
#[derive(Default)]
struct Askers<'a> {
    held: Vec<String>,
    /// Each by where the scene holds it: closed questions borrow their terminal's name and model.
    by_place: HashMap<(*const u8, usize), u32>,
    /// Each by what it says: each open ask holds a copy of its terminal's name and model.
    by_text: HashMap<&'a str, u32>,
}

impl<'a> Askers<'a> {
    /// The index of `text`, folded, in `held`.
    fn index(&mut self, text: &'a str) -> u32 {
        let place = (text.as_ptr(), text.len());
        if let Some(&at) = self.by_place.get(&place) {
            return at;
        }
        let held = &mut self.held;
        let at = *self.by_text.entry(text).or_insert_with(|| {
            held.push(fold(text));
            held.len() as u32 - 1
        });
        self.by_place.insert(place, at);
        at
    }
}

/// What a key does in Find beyond what it changes there.
#[derive(Debug, PartialEq, Eq)]
enum FindKey {
    Changed,
    /// A key that types: the platform commits its text to [`Viewer::find_text`], a dead key's only
    /// once the next key composes a character with it.
    Input,
    Close,
    /// Enter, which chooses the cursor's row ([`Find::choose`]).
    Choose,
    /// Copy: this text goes on the clipboard.
    Copy(String),
    /// Cut: this text goes on the clipboard, or else back to the query where it waits as this
    /// paste ([`Find::paste`]).
    Cut(String, u64),
    /// Ctrl+V or Cmd+V, which reads the clipboard for this paste.
    Paste(u64),
}

struct GoTo {
    prior: Option<SavedInput>,
    files: Files,
    code: CodeOpening,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Files {
    Disabled,
    LineOnly,
    Picker,
}

#[derive(Default)]
enum CodeOpening {
    #[default]
    Idle,
    Checking { request: u64, check: CodeCheck },
    Creating { epoch: u64, camera: Camera, selection: Selection, viewport: Frame },
    Unavailable(Option<String>),
    UpgradeHost,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CodeCheck {
    Initial,
    Refresh,
    FindWinner,
}

impl CodeOpening {
    fn detail(&self) -> &str {
        match self {
            Self::Idle => "Code",
            Self::Checking { .. } | Self::Creating { .. } => "Opening…",
            Self::Unavailable(reason) => reason.as_deref().unwrap_or("Unavailable"),
            Self::UpgradeHost => "Unavailable. Upgrade the host.",
        }
    }
}

enum Destination {
    Tile(String),
    Code(String, Option<RangeInclusive<usize>>),
}

fn code_picker_source(query: &str) -> Option<(&str, Option<RangeInclusive<usize>>)> {
    let (path, suffix) = query.split_once(':').map_or((query, None), |(path, suffix)| (path, Some(suffix)));
    if path.trim().is_empty() || path.contains(char::is_control) {
        return None;
    }
    let Some(suffix) = suffix else { return Some((path, None)) };
    let (first, last) = suffix.split_once('-').unwrap_or((suffix, suffix));
    fn line(text: &str) -> Option<usize> {
        if !text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        text.parse().ok()
    }
    let (first, last) = (line(first)?, line(last)?);
    (first > 0 && last >= first).then_some((path, Some(first..=last)))
}

pub(super) struct Find {
    go_to: Option<GoTo>,
    query: TextInput,
    /// The pastes that wait for the clipboard to land in the query, and the Cuts that wait to hear
    /// whether it took their text.
    waiting: Waiting<TextInput>,
    /// What an input method composes in the query, which goes into it only once it commits.
    composition: Composition,
    /// The stretch of typing that a read of the clipboard for its pastes is for.
    session: u64,
    /// One for each of the scene's objects, in the same order.
    entries: Vec<Entry>,
    /// Each entry's groups in turn, by their indices among the scene's objects.
    groups: Vec<u32>,
    /// Each asker and model that a question names, folded, once however many name it.
    askers: Vec<String>,
    /// The best `ROWS` matches, best first.
    matches: Vec<Found>,
    /// How many objects match in all.
    found: usize,
    cursor: usize,
    /// Enter chose the cursor's row while a paste, or a Cut's text, waited to land in the query,
    /// which may change what matches: the row is chosen once nothing waits ([`Self::chosen`]).
    choosing: bool,
    scroll: UniformListScrollHandle,
}

/// Find closed: a read of the clipboard that waits for its paste stops.
impl Drop for Find {
    fn drop(&mut self) {
        clipboard::abandon(self.session);
    }
}

/// What Find matches each of `scene`'s objects by: its title, and its kind, ID, agent, body, a
/// shape's text, and an arrow's caption; the groups each is a member of, whose titles it matches
/// by too, which their own entries hold; and a question's asker and model, each held once in the
/// list it returns last.
fn entries(scene: &Scene) -> (Vec<Entry>, Vec<u32>, Vec<String>) {
    let objects = &scene.objects;
    // Each membership once, as (member, group) by their indices, in the members' order.
    let mut memberships: Vec<(u32, u32)> = Vec::new();
    if objects.iter().any(|object| !object.members().is_empty()) {
        let indices: HashMap<&str, u32> = (0..)
            .zip(objects)
            .map(|(index, object)| (object.id.as_str(), index))
            .collect();
        for (group, object) in (0..).zip(objects) {
            memberships.extend(
                object
                    .members()
                    .iter()
                    .filter_map(|member| indices.get(member.as_str()))
                    .filter(|&&member| member != group)
                    .map(|&member| (member, group)),
            );
        }
        memberships.sort_unstable();
        memberships.dedup();
    }
    let groups = memberships.iter().map(|&(_, group)| group).collect();
    let open: HashMap<&str, &Ask> = scene
        .asks
        .iter()
        .map(|ask| (ask.id.as_str(), ask))
        .collect();
    let mut askers = Askers::default();
    let mut at = 0;
    let entries = (0..)
        .zip(objects)
        .map(|(index, object)| {
            let start = at;
            while memberships
                .get(at as usize)
                .is_some_and(|&(member, _)| member == index)
            {
                at += 1;
            }
            let asked = match open.get(object.id.as_str()) {
                Some(&ask) => Some(Asked::from(ask)),
                None => scene.asked(object),
            };
            let body = object.body();
            let parts = [object.kind.as_str(), object.id.as_str()]
                .into_iter()
                .chain(object.model())
                .chain(body.into_iter().flat_map(|body| {
                    body.lines
                        .iter()
                        .map(|line| &**line)
                        .chain(body.hint.as_deref())
                }))
                .chain(
                    object
                        .shape()
                        .into_iter()
                        .flat_map(|shape| shape.text.iter().map(|line| &**line)),
                )
                .chain(object.arrow().and_then(|arrow| arrow.caption()));
            let mut text = String::new();
            for part in parts {
                fold_into(&mut text, part);
                text.push('\n');
            }
            Entry {
                title: fold(object.title()),
                text,
                groups: start..at,
                asked: asked.map_or([None; 2], |asked| {
                    [asked.asker, asked.model].map(|text| text.map(|text| askers.index(text)))
                }),
            }
        })
        .collect();
    (entries, groups, askers.held)
}

/// How well the object of `entry` matches `query`, folded, trimmed, and not empty: 0 where its
/// title starts with the query, 1 where a word in its title does, 2 where its title holds each
/// word of the query, and 3 where the rest of what it says holds those its title does not. A word
/// starts where no letter or digit comes before it, past the marks that combine with one: the `ου`
/// that ends `Μαΐου` follows the `ι` and the two marks that `ΐ` folds to, and starts no word.
/// `shared` says whether the title of a group it is a member of, or its asker or model, holds the
/// query's word of an index.
fn rank(entry: &Entry, query: &str, shared: impl Fn(usize) -> bool) -> Option<u8> {
    let title = entry.title.as_str();
    if title.starts_with(query) {
        return Some(0);
    }
    if starts_word(title, query) {
        return Some(1);
    }
    let words = query.split_whitespace();
    if words.clone().all(|word| title.contains(word)) {
        return Some(2);
    }
    words
        .enumerate()
        .all(|(index, word)| title.contains(word) || shared(index) || entry.text.contains(word))
        .then_some(3)
}

/// Find's ranks for a mention query: 0 title prefix, 1 a word in the title, 2 every query word in
/// the title, 3 the rest (kind, id, path, excerpt). An empty query matches at 0. None: no match.
pub(super) fn rank_query(title: &str, rest: &str, query: &str) -> Option<u8> {
    let title = fold(title);
    let rest = fold(rest);
    let query = fold(query.trim());
    if query.is_empty() {
        return Some(0);
    }
    if title.starts_with(&query) {
        return Some(0);
    }
    if starts_word(&title, &query) {
        return Some(1);
    }
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.iter().all(|word| title.contains(*word)) {
        return Some(2);
    }
    words
        .iter()
        .all(|word| title.contains(*word) || rest.contains(*word))
        .then_some(3)
}

/// Whether `text` holds `query`, not empty, where a word starts, as [`rank`] has it. Its first
/// match, which [`str::find`] finds, mostly does; the rest, which can overlap, it looks for by
/// Knuth–Morris–Pratt, and reads what comes before each only back to where the last one started:
/// it takes time in proportion to the two together, however `query` repeats itself or marks pile
/// up.
fn starts_word(text: &str, query: &str) -> bool {
    let Some(first) = text.find(query) else {
        return false;
    };
    // Whether a word starts at byte `at`, read back for a letter or digit only to the last `at`.
    let (mut read, mut after_word) = (0, false);
    let mut starts = |at: usize| {
        if let Some(c) = text[read..at].chars().rfind(|&c| !is_mark(c)) {
            after_word = c.is_alphanumeric();
        }
        read = at;
        !after_word
    };
    if starts(first) {
        return true;
    }
    let (bytes, word) = (text.as_bytes(), query.as_bytes());
    // How long the longest start of `word` that also ends `word[..=at]`, short of it all, is.
    let mut border = vec![0; word.len()];
    let mut matched = 0;
    for (at, &byte) in word.iter().enumerate().skip(1) {
        while matched > 0 && byte != word[matched] {
            matched = border[matched - 1];
        }
        matched += usize::from(byte == word[matched]);
        border[at] = matched;
    }
    // Each match after the first, all of which start on a character: `word[0]` starts one.
    let mut matched = 0;
    for (at, &byte) in bytes.iter().enumerate().skip(first + 1) {
        while matched > 0 && byte != word[matched] {
            matched = border[matched - 1];
        }
        matched += usize::from(byte == word[matched]);
        if matched == word.len() {
            if starts(at + 1 - matched) {
                return true;
            }
            matched = border[matched - 1];
        }
    }
    false
}

/// Which of `query`'s words, folded and trimmed, `text` holds: a group's title, an asker, or a
/// model, worked out once for all the objects that share it.
fn held_words(text: &str, query: &str) -> Vec<bool> {
    query
        .split_whitespace()
        .map(|word| text.contains(word))
        .collect()
}

/// The line of `object`'s body that its row shows: the first that holds a word of `query`, folded
/// as the query is, else its first. It finds the line, and its row shows the line as written.
fn snippet(object: &BoardObject, query: &str) -> Option<usize> {
    let lines = &object.body()?.lines;
    let mut folded = String::new();
    lines
        .iter()
        .position(|line| {
            folded.clear();
            fold_into(&mut folded, line);
            query.split_whitespace().any(|word| folded.contains(word))
        })
        .or((!lines.is_empty()).then_some(0))
}

/// `text` as Find matches it: each character folded alone, to its full case folding in Unicode's
/// `CaseFolding.txt`, so that a query matches however either is cased. `ΟΣ` and `ος` fold to `οσ`,
/// which `ΟΣΑ` holds, where `str::to_lowercase` lowers a sigma that ends a word to `ς`, and
/// `STRASSE` and `Straße` fold to `strasse`.
fn fold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    fold_into(&mut folded, text);
    folded
}

/// Appends `text` to `folded`, folded as `fold` folds it.
fn fold_into(folded: &mut String, text: &str) {
    if text.is_ascii() {
        let start = folded.len();
        folded.push_str(text);
        folded[start..].make_ascii_lowercase();
        return;
    }
    for c in text.chars() {
        match FOLDS.binary_search_by_key(&c, |&(from, _)| from) {
            Ok(at) => folded.push_str(FOLDS[at].1),
            Err(_) => folded.extend(c.to_lowercase()),
        }
    }
}

impl Find {
    fn new(scene: &Scene) -> Self {
        Self::with_mode(scene, None)
    }

    fn with_mode(scene: &Scene, go_to: Option<GoTo>) -> Self {
        let (entries, groups, askers) = Default::default();
        let mut find = Self {
            go_to,
            query: TextInput::new(String::new(), LINE),
            waiting: Waiting::default(),
            composition: Composition::default(),
            session: 0,
            entries,
            groups,
            askers,
            matches: Vec::new(),
            found: 0,
            cursor: 0,
            choosing: false,
            scroll: UniformListScrollHandle::new(),
        };
        find.reindex(scene, None);
        find
    }

    pub(super) fn is_go_to(&self) -> bool {
        self.go_to.is_some()
    }

    pub(super) fn go_to_session(&self) -> Option<u64> {
        self.go_to.as_ref().map(|_| self.session)
    }

    fn code_picker(&self) -> bool {
        self.go_to.as_ref().is_some_and(|mode| mode.files == Files::Picker)
    }

    fn source(&self, scene: &Scene) -> Option<(&str, Option<RangeInclusive<usize>>)> {
        if scene.closed {
            return None;
        }
        let query = self.query.text().trim();
        if query.len() > 4096 {
            return None;
        }
        match self.go_to.as_ref()?.files {
            Files::Disabled => None,
            Files::LineOnly => explicit_file_line(query).map(|(path, line)| (path, Some(line..=line))),
            Files::Picker => code_picker_source(query),
        }
    }

    fn destination(&self, scene: &Scene, row: usize) -> Option<Destination> {
        if let Some(found) = self.matches.get(row) {
            return Some(Destination::Tile(scene.objects[found.index].id.clone()));
        }
        let (path, range) = self.source(scene).filter(|_| row == 0)?;
        Some(Destination::Code(path.into(), range))
    }

    fn resolve_tile<'a>(&self, scene: &'a Scene, id: &str) -> Option<&'a BoardObject> {
        self.matches.iter().map(|found| &scene.objects[found.index]).find(|object| object.id == id)
    }

    /// The object under the cursor, in the scene that Find last matched.
    pub(super) fn current<'a>(&self, scene: &'a Scene) -> Option<&'a BoardObject> {
        let found = self.matches.get(self.cursor)?;
        scene.objects.get(found.index)
    }

    /// `scene` replaces the one that Find matched: it matches anew, with the cursor on the object
    /// `keep`, if it still matches.
    pub(super) fn reindex(&mut self, scene: &Scene, keep: Option<&str>) {
        if !self.code_picker() {
            (self.entries, self.groups, self.askers) = entries(scene);
        }
        self.refilter(scene, keep);
    }

    /// The groups that the object of `entry` is a member of, by their indices among the scene's
    /// objects.
    fn member_of(&self, entry: &Entry) -> &[u32] {
        &self.groups[entry.groups.start as usize..entry.groups.end as usize]
    }

    /// Matches the query: with none, every object, in reading order.
    fn refilter(&mut self, scene: &Scene, keep: Option<&str>) {
        let source = self.source(scene).is_some();
        if source || self.code_picker() {
            self.matches.clear();
            self.found = usize::from(source);
            self.cursor = 0;
            if source {
                self.scroll.scroll_to_item(0, ScrollStrategy::Nearest);
            }
            return;
        }
        let objects = &scene.objects;
        let query = fold(self.query.text().trim());
        // Which of the query's words each group's title holds, for all of its members, and each
        // asker and model, for all the questions that name it.
        let mut holds: HashMap<u32, Vec<bool>> = HashMap::new();
        let said: Vec<Vec<bool>> = if query.is_empty() {
            Vec::new()
        } else {
            let askers = self.askers.iter();
            askers.map(|text| held_words(text, &query)).collect()
        };
        let mut ranked: Vec<(u8, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                if self.is_go_to() && objects[index].drawable_frame().is_none() {
                    return None;
                }
                let rank = if query.is_empty() {
                    0
                } else {
                    let member_of = self.member_of(entry);
                    for &group in member_of {
                        holds.entry(group).or_insert_with(|| {
                            held_words(&self.entries[group as usize].title, &query)
                        });
                    }
                    rank(entry, &query, |word| {
                        member_of.iter().any(|group| holds[group][word])
                            || entry
                                .asked
                                .iter()
                                .flatten()
                                .any(|&at| said[at as usize][word])
                    })?
                };
                Some((rank, index))
            })
            .collect();
        self.found = ranked.len();
        ranked.sort_by(|&(a_rank, a), &(b_rank, b)| {
            let (a, b) = (objects[a].frame, objects[b].frame);
            a_rank
                .cmp(&b_rank)
                .then(a.y.total_cmp(&b.y))
                .then(a.x.total_cmp(&b.x))
        });
        self.matches = ranked
            .into_iter()
            .take(ROWS)
            .map(|(_, index)| Found {
                index,
                line: snippet(&objects[index], &query),
            })
            .collect();
        self.cursor = keep
            .and_then(|id| {
                self.matches
                    .iter()
                    .position(|found| objects[found.index].id == id)
            })
            .unwrap_or(0);
        if !self.matches.is_empty() {
            self.scroll
                .scroll_to_item(self.cursor, ScrollStrategy::Nearest);
        }
    }

    fn query_changed(&mut self, scene: &Scene) {
        if let Some(go_to) = &mut self.go_to {
            go_to.code = CodeOpening::Idle;
        }
        self.refilter(scene, None);
    }

    /// What is typed.
    pub(super) fn query(&self) -> &TextInput {
        &self.query
    }

    /// What an input method composes in the query.
    pub(super) fn composition(&self) -> &Composition {
        &self.composition
    }

    /// Text the platform commits, over `range` of the query as it shows, with what an input method
    /// composes, in UTF-16 units, if it names one, or else over what it composed, or what the
    /// query selects ([`Composition::commit`]). Typing takes back an Enter that waits for the
    /// query; a commit that types nothing, as an input method's cancelling does, leaves it.
    /// Returns whether what shows changed.
    fn type_text(&mut self, scene: &Scene, range: Option<Range<usize>>, text: &str) -> bool {
        let commit = self.composition.commit(&self.query, range, text);
        self.take(scene, commit)
    }

    fn take(&mut self, scene: &Scene, commit: Commit) -> bool {
        let Commit::Type(at, text) = commit else {
            return commit == Commit::Kept(true);
        };
        self.choosing = false;
        self.waiting.type_text(&mut self.query, at, &text);
        self.query_changed(scene);
        true
    }

    /// What an input method composes now in the query ([`Composition::mark`]), as AppKit counts
    /// the range it names on macOS. Composing takes back an Enter that waits for the query, as
    /// typing does. Returns whether what shows changed.
    fn compose(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) -> bool {
        let relative = cfg!(target_os = "macos");
        let changed = self
            .composition
            .mark(&self.query, range, text, selected, relative);
        if changed && !self.composition.is_empty() {
            self.choosing = false;
            if let Some(go_to) = &mut self.go_to {
                go_to.code = CodeOpening::Idle;
            }
        }
        changed
    }

    /// The input method stopped composing: what it composed stays if `accept`, as AppKit's
    /// `unmarkText` has it, or else goes. Returns whether what shows changed.
    fn uncompose(&mut self, scene: &Scene, accept: bool) -> bool {
        if !accept {
            return self.composition.unmark();
        }
        let commit = self.composition.accept(&self.query);
        self.take(scene, commit)
    }

    /// The clipboard answered paste `id` with `pasted`, the first line of what it holds, or with
    /// nothing; or it refused the text of Cut `id`, `pasted`, or took it. What an input method
    /// composes stays in place of what it replaces. Returns whether what shows changed: the query,
    /// which Find filters by anew, or only where what is composed shows in it.
    fn paste(&mut self, scene: &Scene, id: u64, pasted: Option<String>) -> bool {
        let mut keep = self.composition.held();
        let changed = self
            .waiting
            .came(&mut self.query, id, pasted, keep.as_mut_slice())
            .is_some_and(|heard| heard.changed);
        let moved = self.composition.moved(&self.query, keep);
        if changed {
            self.query_changed(scene);
        }
        changed || moved
    }

    /// Enter: the cursor's row, unless a paste, or a Cut's text, waits to land in the query,
    /// which may change what matches: then Find waits for it, and chooses the cursor's row of what
    /// matches once nothing waits ([`Self::chosen`]), unless another key comes first.
    fn choose(&mut self, latch: impl FnOnce()) -> Option<usize> {
        self.choosing = !self.waiting.is_empty();
        if self.choosing {
            latch();
            None
        } else {
            Some(self.cursor)
        }
    }

    /// The row that an Enter which waited for the query chooses, now that nothing waits to land
    /// in it, if one waited.
    fn chosen(&mut self) -> Option<usize> {
        if !self.choosing || !self.waiting.is_empty() {
            return None;
        }
        self.choosing = false;
        Some(self.cursor)
    }

    /// What `stroke` does in Find, if it is Find's: it moves the cursor, or closes Find or chooses
    /// the cursor's row ([`Self::choose`]), or it edits the query, or it types. Ctrl+P and Ctrl+N
    /// move, as in a terminal. Any key but Enter takes back an Enter that waits for the query.
    fn key(&mut self, scene: &Scene, stroke: &Keystroke) -> Option<FindKey> {
        let mods = stroke.modifiers;
        let key = stroke.key.as_str();
        let (list, plain) = (!mods.control && !mods.platform, !mods.alt && !mods.shift);
        if !(key == "enter" && list && plain) {
            self.choosing = false;
        }
        match key {
            "p" | "n" if mods.control && !mods.platform && plain => self.step(key == "p"),
            "up" | "down" if list && plain => self.step(key == "up"),
            "pageup" | "pagedown" if list && plain => self.page(key == "pageup"),
            "tab" if list && !mods.alt => self.step(mods.shift),
            "escape" if list && plain => return Some(FindKey::Close),
            "enter" if list && plain => {
                self.composition.unmark();
                return Some(FindKey::Choose);
            }
            _ => {
                let edit = match self.query.key(stroke) {
                    Some(Key::Edit(edit)) => {
                        // A key that moves ends what an input method composes, which stays out of
                        // the query; one that erases ends it alone.
                        if self.composition.unmark() && matches!(edit, Edit::Erase(_)) {
                            return Some(FindKey::Changed);
                        }
                        if !self.waiting.edit(&mut self.query, edit) {
                            return Some(FindKey::Changed);
                        }
                        FindKey::Changed
                    }
                    Some(Key::Kept) => return Some(FindKey::Changed),
                    // What it replaces goes at once.
                    Some(Key::Paste) => {
                        // What an input method composes goes first: its place would not follow.
                        self.composition.unmark();
                        let replaces = !self.query.selection().is_empty();
                        let id = self.waiting.paste(&mut self.query);
                        if !replaces {
                            if let Some(mode) = &mut self.go_to {
                                mode.code = CodeOpening::Idle;
                            }
                            return Some(FindKey::Paste(id));
                        }
                        FindKey::Paste(id)
                    }
                    Some(Key::Copy) => return Some(FindKey::Copy(self.query.selected().into())),
                    Some(Key::Cut) => {
                        self.composition.unmark();
                        let cut = self.query.selected().into();
                        FindKey::Cut(cut, self.waiting.cut(&mut self.query))
                    }
                    None if list => {
                        stroke
                            .key_char
                            .as_deref()
                            .filter(|text| !text.chars().any(char::is_control))?;
                        return Some(FindKey::Input);
                    }
                    None => return None,
                };
                self.query_changed(scene);
                return Some(edit);
            }
        }
        Some(FindKey::Changed)
    }

    fn step(&mut self, previous: bool) {
        let count = self.matches.len();
        if count != 0 {
            self.cursor = (self.cursor + if previous { count - 1 } else { 1 }) % count;
            self.scroll
                .scroll_to_item(self.cursor, ScrollStrategy::Nearest);
        }
    }

    /// Moves the cursor a page down, or up for `previous`, as far as the last or first match.
    fn page(&mut self, previous: bool) {
        let Some(last) = self.matches.len().checked_sub(1) else {
            return;
        };
        self.cursor = if previous {
            self.cursor.saturating_sub(PAGE)
        } else {
            (self.cursor + PAGE).min(last)
        };
        self.scroll
            .scroll_to_item(self.cursor, ScrollStrategy::Nearest);
    }

    /// The line under the title of the object of `found`: its kind, the title of each group it
    /// is a member of, and the line of its body that holds what is typed, as far as the row
    /// might show.
    fn detail(&self, scene: &Scene, found: &Found) -> String {
        let object = &scene.objects[found.index];
        let groups = self
            .member_of(&self.entries[found.index])
            .iter()
            .map(|&group| scene.objects[group as usize].title());
        let line = found.line.and_then(|line| object.body()?.lines.get(line));
        let mut detail = object.kind.as_str().to_owned();
        for part in groups.chain(line.map(|line| &**line)) {
            if detail.len() >= DETAIL_BYTES {
                break;
            }
            detail.push_str("   ·   ");
            detail.push_str(&short_line(part));
        }
        detail
    }

    /// Find's rows `range`, of its matches and, past them, how many more match: only those that
    /// show, so that what it lays out and draws stays the same however many match.
    fn rows(&self, scene: &Scene, range: Range<usize>, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Vec<AnyElement> {
        range
            .map(|row| {
                let destination = self.destination(scene, row);
                let (title, detail) = if let Some(found) = self.matches.get(row) {
                    {
                        let object = &scene.objects[found.index];
                        let title = scene.asked(object).map_or_else(|| short_line(object.title()), |asked| super::question::asks(&asked));
                        (title, self.detail(scene, found))
                    }
                } else if let Some(Destination::Code(path, range)) = &destination {
                    let title = match range {
                        Some(range) if range.start() == range.end() => short_line(&format!("{path}:{}", range.start())),
                        Some(range) => short_line(&format!("{path}:{}-{}", range.start(), range.end())),
                        None => short_line(path),
                    };
                    let state = match super::file_open::media(path).filter(|_| self.code_picker() && range.is_none()) {
                        Some(super::file_open::Media::Image) => "Image",
                        Some(super::file_open::Media::Video) => "Video",
                        None => self.go_to.as_ref().map_or("Code", |mode| mode.code.detail()),
                    };
                    (title, state.into())
                } else {
                    let more = self.found - self.matches.len();
                    return no_rows(if self.is_go_to() {
                        format!("+{more}")
                    } else {
                        format!("{more} more: type to narrow")
                    }).text_size(chrome.px(13.)).into_any_element();
                };
                let destination = destination.expect("a result row has a destination");
                let session = self.session;
                div()
                    .pb(chrome.px(ROW_GAP))
                    .child(
                        list_row(row == self.cursor)
                            .h(chrome.px(LIST_ROW))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(chrome.px(13.))
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(chrome.px(11.))
                                            .text_color(rgb(MUTED))
                                            .child(detail),
                                    ),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    if event.click_count == 1 {
                                        viewer.choose_destination(session, &destination, window, cx);
                                        // The second press may now hit the canvas instead of the row.
                                        viewer.overlay_click = viewer.find.is_none();
                                        cx.notify();
                                    }
                                }),
                            ),
                    )
                    .into_any_element()
            })
            .collect()
    }

    pub(super) fn render(&self, scene: &Scene, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let objects = &scene.objects;
        let picker = self.code_picker();
        let rows = if self.found == 0 {
            no_rows(if picker {
                "Enter a file path on the board host.".into()
            } else if objects.is_empty() {
                "Board is empty".into()
            } else {
                "No matching objects".into()
            })
            .text_size(chrome.px(13.))
            .into_any_element()
        } else {
            let count = self.matches.len()
                + usize::from(self.found > self.matches.len());
            uniform_list(
                "found",
                count,
                cx.processor(|viewer: &mut Viewer, range: Range<usize>, _, cx| {
                    match (&viewer.find, &viewer.scene) {
                        (Some(find), Some(scene)) => find.rows(scene, range, viewer.chrome_text(), cx),
                        _ => Vec::new(),
                    }
                }),
            )
            // As tall as its rows, each with the gap under it, up to seven and a bit of them.
            .h(chrome.px((count as f32 * (LIST_ROW + ROW_GAP)).min(LIST_HEIGHT)))
            .min_h_0()
            .track_scroll(&self.scroll)
            .into_any_element()
        };
        let count = div()
            .flex_none()
            .text_size(chrome.px(11.))
            .text_color(rgb(MUTED))
            .child(if self.is_go_to() { self.found.to_string() } else { format!("{} of {}", self.found, objects.len()) });
        let panel = div()
            .max_w(chrome.px(480.))
            .text_size(chrome.px(15.))
            .child(if picker {
                div().font_weight(gpui::FontWeight::SEMIBOLD).child("Open File")
            } else if self.is_go_to() {
                div().font_weight(gpui::FontWeight::SEMIBOLD).child("Go to")
            } else {
                chrome_heading(
                    div().font_weight(gpui::FontWeight::SEMIBOLD).child("Find on board"),
                    "Esc to dismiss",
                    chrome,
                )
            })
            .child(
                field(
                    &self.query,
                    self.composition.composing(),
                    match &self.go_to {
                        Some(mode) if mode.files == Files::Picker => "path, path:line, or path:first-last",
                        Some(mode) if mode.files == Files::LineOnly && !scene.closed => "Tile, group, or path:line",
                        Some(_) => "Tile or group",
                        None => "Title, kind, group, agent or text",
                    },
                    chrome,
                    cx,
                )
                .justify_between()
                .gap_2()
                .when(!picker, |field| field.child(count)),
            )
            .child(rows);
        modal(panel, 56., cx, Viewer::dismiss_find)
    }
}

impl Viewer {
    pub(super) fn open_go_to(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.open_navigation_picker(false, window, cx)
    }

    pub(super) fn open_code_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if editable(&self.availability, &self.scene).is_none_or(|scene| scene.closed) {
            self.edits.notice = Some("Board editing is unavailable.".into());
            return false;
        }
        self.open_navigation_picker(true, window, cx)
    }

    fn open_navigation_picker(&mut self, code_picker: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(find) = self.find.as_mut().filter(|find| find.is_go_to() && find.code_picker() == code_picker) {
            find.composition.unmark();
            find.choosing = false;
            find.waiting.edit(&mut find.query, Edit::All);
        } else {
            if self.navigation_takes_text()
                || self.space_down
                || self.drag.is_some()
                || self.terminals.pointer_active()
                || self.browsers.dragging()
                || self.zoom_clamp.is_some()
                || !self.availability.records_navigation()
            {
                return false;
            }
            // Go To leads to the board, so the work panel beside it gives the keys back.
            if self.drawer {
                self.set_drawer(false);
            }
            let Some(scene) = self.scene.as_ref().filter(|scene| {
                !scene.closed || matches!(self.availability, super::Availability::Captured)
            }) else {
                return false;
            };
            let mode = GoTo {
                prior: self.capture_prior(),
                files: if code_picker {
                    Files::Picker
                } else if self.edit_scene().is_some() {
                    Files::LineOnly
                } else {
                    Files::Disabled
                },
                code: CodeOpening::Idle,
            };
            self.install_find(Find::with_mode(scene, Some(mode)), window, cx);
        }
        cx.notify();
        true
    }

    fn dismiss_find(&mut self) {
        if let Some(saved) = self.find.take().and_then(|mut find| find.go_to.take()?.prior)
            && matches!(self.availability, super::Availability::Live)
        {
            self.restore_input(saved);
        }
    }

    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = &self.scene else {
            return;
        };
        self.install_find(Find::new(scene), window, cx);
    }

    fn install_find(&mut self, mut find: Find, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_tile(window, cx);
        find.session = self.answering.stretch();
        self.find = Some(find);
        self.space_down = false;
        self.drag = None;
        self.overlay_click = false;
    }

    pub(super) fn find_key(
        &mut self,
        stroke: &Keystroke,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (Some(find), Some(scene)) = (&mut self.find, &self.scene) else {
            return false;
        };
        let Some(key) = find.key(scene, stroke).filter(|key| *key != FindKey::Input) else {
            // Not Find's, or text, which the platform commits to `find_text`.
            return false;
        };
        let session = find.session;
        // What Find takes types nothing besides.
        cx.stop_propagation();
        match key {
            FindKey::Changed | FindKey::Input => {}
            FindKey::Close => self.dismiss_find(),
            FindKey::Choose => {
                if !held {
                    let row = find.choose(|| {
                        Self::latch_keys(
                            &mut self.answering,
                            #[cfg(target_os = "linux")]
                            &mut self.keys,
                        );
                    });
                    if let Some(row) = row {
                        self.choose_found(row, window, cx);
                    }
                }
            }
            FindKey::Copy(text) => clipboard::write(cx, text).detach(),
            FindKey::Cut(text, id) => {
                Self::cut(window, cx, text, move |viewer, back, window, cx| {
                    let landed = match (&mut viewer.find, &viewer.scene) {
                        (Some(find), Some(scene)) if find.session == session => {
                            find.paste(scene, id, back)
                        }
                        _ => return false,
                    };
                    let chose = viewer.found_settled(window, cx);
                    landed || chose
                })
            }
            FindKey::Paste(id) => self.paste_found(session, id, window, cx),
        }
        cx.notify();
        true
    }

    /// Ctrl+V in Find: what the clipboard holds lands in the query once it is read, if Find is
    /// still open.
    fn paste_found(&self, session: u64, id: u64, window: &Window, cx: &mut Context<Self>) {
        let pasted = clipboard::text(cx, session, id);
        cx.spawn_in(window, async move |this, cx| {
            let pasted = pasted.await.map(Pasted::into_line);
            let _ = this.update_in(cx, |viewer, window, cx| {
                let landed = match (&mut viewer.find, &viewer.scene) {
                    (Some(find), Some(scene)) if find.session == session => {
                        find.paste(scene, id, pasted)
                    }
                    _ => return,
                };
                let chose = viewer.found_settled(window, cx);
                if landed || chose {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// What waited to land in Find's query landed, or never will: an Enter that waited for it
    /// chooses the cursor's row now, of what matches. Returns whether it did.
    fn found_settled(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(row) = self.find.as_mut().and_then(Find::chosen) else {
            return false;
        };
        self.choose_found(row, window, cx);
        true
    }

    /// Text the platform commits while Find has the keys: what a key typed, AltGr's character and
    /// the one a dead key composes with the next key among them, or an input method's, over
    /// `range` of the query as it shows in UTF-16 units if it names one ([`Find::type_text`]).
    /// Returns whether what shows changed.
    pub(super) fn find_text(&mut self, range: Option<Range<usize>>, text: &str) -> bool {
        match (&mut self.find, &self.scene) {
            (Some(find), Some(scene)) => find.type_text(scene, range, text),
            _ => false,
        }
    }

    /// What an input method composes while Find has the keys ([`Find::compose`]). Returns
    /// whether what shows changed.
    pub(super) fn find_compose(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) -> bool {
        self.find
            .as_mut()
            .is_some_and(|find| find.compose(range, text, selected))
    }

    /// The input method stopped composing in Find's query: what it composed stays if `accept`,
    /// or else goes. Returns whether what shows changed.
    pub(super) fn find_uncompose(&mut self, accept: bool) -> bool {
        match (&mut self.find, &self.scene) {
            (Some(find), Some(scene)) => find.uncompose(scene, accept),
            (Some(find), None) => find.composition.unmark(),
            (None, _) => false,
        }
    }

    fn choose_found(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(find), Some(scene)) = (&self.find, &self.scene) else {
            return;
        };
        if let Some(destination) = find.destination(scene, row) {
            self.choose_destination(find.session, &destination, window, cx);
        }
    }

    fn choose_destination(
        &mut self,
        session: u64,
        destination: &Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(find), Some(scene)) = (&self.find, &self.scene) else {
            return;
        };
        if find.session != session {
            return;
        }
        let go_to = find.is_go_to();
        if go_to && (!self.availability.records_navigation()
            || scene.closed && !matches!(self.availability, super::Availability::Captured))
        {
            return;
        }
        let Destination::Tile(id) = destination else {
            if let Destination::Code(path, range) = destination
                && find.source(scene).is_some_and(|(wanted_path, wanted_range)| wanted_path == path && &wanted_range == range)
            {
                if range.is_none() && super::file_open::media(path).is_some() {
                    self.find = None;
                    self.terminals.cancel_scroll_for_go_to(&self.browsers);
                    self.open_media(path, window, cx);
                } else {
                    self.check_go_to_code(CodeCheck::Initial);
                }
                cx.notify();
            }
            return;
        };
        let Some(object) = find.resolve_tile(scene, id) else {
            return;
        };
        let destination = if go_to {
            let viewport = self.navigation_viewport(window);
            let Some(camera) = nav_history::present(self.camera, scene, object, viewport, true) else {
                return;
            };
            self.terminals.cancel_scroll_for_go_to(&self.browsers);
            camera
        } else {
            let mut camera = self.camera;
            if let Some(frame) = object.drawable_frame() {
                focus(&mut camera, frame, self.viewport(window));
            }
            camera
        };
        self.navigation.jump(
            &mut self.camera,
            &mut self.selection,
            destination,
            &object.id,
            self.availability.records_navigation(),
        );
        if go_to && object.kind == Kind::Terminal && matches!(self.availability, super::Availability::Live) {
            self.terminals.focus_ready(&object.id, destination.zoom());
        }
        self.reconcile_group_selection();
        self.reveal_selected();
        self.clear_walk();
        self.link_notice = None;
        self.find = None;
        self.acknowledge_selection(go_to && self.terminals.typing().is_some(), cx);
    }

    fn go_to_code_scene(&self) -> Option<&Scene> {
        if self.drawer || self.composer.focused() || self.dialogs().into_iter().filter(|open| *open).count() != 1 {
            return None;
        }
        editable(&self.availability, &self.scene).filter(|scene| !scene.closed)
    }

    fn check_go_to_code(&mut self, check: CodeCheck) {
        let Some(scene) = self.go_to_code_scene() else { return };
        let Some(find) = &self.find else { return };
        let Some(mode) = &find.go_to else { return };
        if self.edits.busy() || matches!(mode.code, CodeOpening::Checking { .. } | CodeOpening::Creating { .. }) {
            return;
        }
        let Some((path, range)) = find.source(scene) else { return };
        let epoch = scene.epoch;
        let path = resolved(path, &scene.root).into_owned();
        let request = self.answering.stretch();
        self.find.as_mut().unwrap().go_to.as_mut().unwrap().code =
            if self.host.as_ref().is_some_and(|host| host.validate_code_location(
                epoch, request, path, range, check == CodeCheck::Refresh,
            ).is_ok()) {
                CodeOpening::Checking { request, check }
            } else {
                CodeOpening::Unavailable(None)
            };
    }

    pub(super) fn checked_go_to_code(
        &mut self, epoch: u64, request: u64, location: Result<CodeLocation, TransportError>,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        if self.scene.as_ref().is_none_or(|scene| scene.epoch != epoch) {
            return;
        }
        let Some(mode) = self.find.as_mut().and_then(|find| find.go_to.as_mut()) else { return };
        let CodeOpening::Checking { request: pending, check } = mode.code else { return };
        if pending != request {
            return;
        }
        mode.code = CodeOpening::Unavailable(None);
        cx.notify();
        let CodeLocation { path, matches } = match location {
            Ok(location) => location,
            Err(TransportError::Server { code, .. }) if code == "conflict" && check == CodeCheck::Initial => {
                self.check_go_to_code(CodeCheck::Refresh);
                return;
            }
            Err(TransportError::Server { code, message }) if code == "invalid_params"
                && (message.starts_with("missing line; code.validate_location takes ")
                    || message.starts_with("unknown param endLine; code.validate_location takes ")) =>
            {
                mode.code = CodeOpening::UpgradeHost;
                return;
            }
            Err(TransportError::Server { message, .. }) => {
                mode.code = CodeOpening::Unavailable(Some(short_line(&message)));
                return;
            }
            Err(_) => return,
        };
        let Some(matches) = matches else {
            mode.code = CodeOpening::UpgradeHost;
            return;
        };
        let Some(scene) = self.go_to_code_scene().filter(|_| !self.edits.busy()) else { return };
        let Some((_, range)) = self.find.as_ref().and_then(|find| find.source(scene)) else { return };
        let reuse = (!matches.is_empty()).then(|| scene.on_board().find_map(|object| {
            if object.kind != Kind::Code || !object.live_code_source || object.archived()
                || matches.get(&object.id) != Some(&object.rev)
            {
                return None;
            }
            Some((object.id.clone(), object.drawable_frame()?))
        })).flatten();
        if let Some((id, frame)) = reuse {
            self.find = None;
            self.terminals.cancel_scroll_for_go_to(&self.browsers);
            self.show_link_target(&id, frame, window);
            self.acknowledge_selection(false, cx);
            self.code.refresh_at(&id, range.map_or(1, |range| *range.start()));
            return;
        }
        if !matches.is_empty() {
            if check == CodeCheck::Initial {
                self.check_go_to_code(CodeCheck::Refresh);
            }
            return;
        }
        if check == CodeCheck::FindWinner {
            return;
        }
        let frame = self.new_tile_frame(super::file_open::CODE, window);
        self.find.as_mut().unwrap().go_to.as_mut().unwrap().code = CodeOpening::Creating {
            epoch,
            camera: self.camera,
            selection: self.selection.clone(),
            viewport: self.clear_of_chrome(self.viewport(window)),
        };
        let edit = self.edits.author(epoch, EditAction::CreateCode {
            frame, path, range, reference: None, require_location: true,
        });
        self.send_edit(edit);
    }

    pub(super) fn finish_go_to_code(&mut self, outcome: CodeCreation) {
        let Some(mode) = self.find.as_mut().and_then(|find| find.go_to.as_mut()) else { return };
        if !matches!(mode.code, CodeOpening::Creating { .. }) {
            return;
        }
        let CodeOpening::Creating { epoch, camera, selection, viewport } =
            std::mem::replace(&mut mode.code, CodeOpening::Unavailable(None))
        else { return };
        if self.camera.offset != camera.offset || self.camera.zoom() != camera.zoom() || self.selection != selection {
            return;
        }
        let Some(scene) = self.go_to_code_scene().filter(|scene| scene.epoch == epoch) else { return };
        let id = match outcome {
            CodeCreation::Created(id) => id,
            CodeCreation::Conflict => {
                // The edit stream refreshes the board before reporting the conflict.
                self.check_go_to_code(CodeCheck::FindWinner);
                return;
            }
            CodeCreation::Refused => return,
        };
        let Some(frame) = scene.object(&id).and_then(BoardObject::drawable_frame)
        else { return };
        self.find = None;
        self.clear_walk();
        self.terminals.cancel_scroll_for_go_to(&self.browsers);
        self.link_notice = None;
        let after = nav_history::pan_to(camera, frame, viewport);
        self.navigation.jump(&mut self.camera, &mut self.selection, after, &id, true);
        self.reconcile_group_selection();
        self.reveal_selected();
    }
}

/// Each character whose full case folding, in the `CaseFolding.txt` of Unicode 18 as
/// `char::UNICODE_VERSION` has it, with statuses C and F, is not its lowercase as
/// `char::to_lowercase` gives it, with that folding lowercased, in order. Every other character
/// folds to its lowercase: where its folding differs from that by case alone, as Cherokee's does,
/// which folds to capitals, the lowercase tells the same characters apart.
const FOLDS: &[(char, &str)] = &[
    ('\u{b5}', "\u{3bc}"),
    ('\u{df}', "ss"),
    ('\u{149}', "\u{2bc}n"),
    ('\u{17f}', "s"),
    ('\u{1f0}', "j\u{30c}"),
    ('\u{345}', "\u{3b9}"),
    ('\u{390}', "\u{3b9}\u{308}\u{301}"),
    ('\u{3b0}', "\u{3c5}\u{308}\u{301}"),
    ('\u{3c2}', "\u{3c3}"),
    ('\u{3d0}', "\u{3b2}"),
    ('\u{3d1}', "\u{3b8}"),
    ('\u{3d5}', "\u{3c6}"),
    ('\u{3d6}', "\u{3c0}"),
    ('\u{3f0}', "\u{3ba}"),
    ('\u{3f1}', "\u{3c1}"),
    ('\u{3f5}', "\u{3b5}"),
    ('\u{587}', "\u{565}\u{582}"),
    ('\u{1c80}', "\u{432}"),
    ('\u{1c81}', "\u{434}"),
    ('\u{1c82}', "\u{43e}"),
    ('\u{1c83}', "\u{441}"),
    ('\u{1c84}', "\u{442}"),
    ('\u{1c85}', "\u{442}"),
    ('\u{1c86}', "\u{44a}"),
    ('\u{1c87}', "\u{463}"),
    ('\u{1c88}', "\u{a64b}"),
    ('\u{1e96}', "h\u{331}"),
    ('\u{1e97}', "t\u{308}"),
    ('\u{1e98}', "w\u{30a}"),
    ('\u{1e99}', "y\u{30a}"),
    ('\u{1e9a}', "a\u{2be}"),
    ('\u{1e9b}', "\u{1e61}"),
    ('\u{1e9e}', "ss"),
    ('\u{1f50}', "\u{3c5}\u{313}"),
    ('\u{1f52}', "\u{3c5}\u{313}\u{300}"),
    ('\u{1f54}', "\u{3c5}\u{313}\u{301}"),
    ('\u{1f56}', "\u{3c5}\u{313}\u{342}"),
    ('\u{1f80}', "\u{1f00}\u{3b9}"),
    ('\u{1f81}', "\u{1f01}\u{3b9}"),
    ('\u{1f82}', "\u{1f02}\u{3b9}"),
    ('\u{1f83}', "\u{1f03}\u{3b9}"),
    ('\u{1f84}', "\u{1f04}\u{3b9}"),
    ('\u{1f85}', "\u{1f05}\u{3b9}"),
    ('\u{1f86}', "\u{1f06}\u{3b9}"),
    ('\u{1f87}', "\u{1f07}\u{3b9}"),
    ('\u{1f88}', "\u{1f00}\u{3b9}"),
    ('\u{1f89}', "\u{1f01}\u{3b9}"),
    ('\u{1f8a}', "\u{1f02}\u{3b9}"),
    ('\u{1f8b}', "\u{1f03}\u{3b9}"),
    ('\u{1f8c}', "\u{1f04}\u{3b9}"),
    ('\u{1f8d}', "\u{1f05}\u{3b9}"),
    ('\u{1f8e}', "\u{1f06}\u{3b9}"),
    ('\u{1f8f}', "\u{1f07}\u{3b9}"),
    ('\u{1f90}', "\u{1f20}\u{3b9}"),
    ('\u{1f91}', "\u{1f21}\u{3b9}"),
    ('\u{1f92}', "\u{1f22}\u{3b9}"),
    ('\u{1f93}', "\u{1f23}\u{3b9}"),
    ('\u{1f94}', "\u{1f24}\u{3b9}"),
    ('\u{1f95}', "\u{1f25}\u{3b9}"),
    ('\u{1f96}', "\u{1f26}\u{3b9}"),
    ('\u{1f97}', "\u{1f27}\u{3b9}"),
    ('\u{1f98}', "\u{1f20}\u{3b9}"),
    ('\u{1f99}', "\u{1f21}\u{3b9}"),
    ('\u{1f9a}', "\u{1f22}\u{3b9}"),
    ('\u{1f9b}', "\u{1f23}\u{3b9}"),
    ('\u{1f9c}', "\u{1f24}\u{3b9}"),
    ('\u{1f9d}', "\u{1f25}\u{3b9}"),
    ('\u{1f9e}', "\u{1f26}\u{3b9}"),
    ('\u{1f9f}', "\u{1f27}\u{3b9}"),
    ('\u{1fa0}', "\u{1f60}\u{3b9}"),
    ('\u{1fa1}', "\u{1f61}\u{3b9}"),
    ('\u{1fa2}', "\u{1f62}\u{3b9}"),
    ('\u{1fa3}', "\u{1f63}\u{3b9}"),
    ('\u{1fa4}', "\u{1f64}\u{3b9}"),
    ('\u{1fa5}', "\u{1f65}\u{3b9}"),
    ('\u{1fa6}', "\u{1f66}\u{3b9}"),
    ('\u{1fa7}', "\u{1f67}\u{3b9}"),
    ('\u{1fa8}', "\u{1f60}\u{3b9}"),
    ('\u{1fa9}', "\u{1f61}\u{3b9}"),
    ('\u{1faa}', "\u{1f62}\u{3b9}"),
    ('\u{1fab}', "\u{1f63}\u{3b9}"),
    ('\u{1fac}', "\u{1f64}\u{3b9}"),
    ('\u{1fad}', "\u{1f65}\u{3b9}"),
    ('\u{1fae}', "\u{1f66}\u{3b9}"),
    ('\u{1faf}', "\u{1f67}\u{3b9}"),
    ('\u{1fb2}', "\u{1f70}\u{3b9}"),
    ('\u{1fb3}', "\u{3b1}\u{3b9}"),
    ('\u{1fb4}', "\u{3ac}\u{3b9}"),
    ('\u{1fb6}', "\u{3b1}\u{342}"),
    ('\u{1fb7}', "\u{3b1}\u{342}\u{3b9}"),
    ('\u{1fbc}', "\u{3b1}\u{3b9}"),
    ('\u{1fbe}', "\u{3b9}"),
    ('\u{1fc2}', "\u{1f74}\u{3b9}"),
    ('\u{1fc3}', "\u{3b7}\u{3b9}"),
    ('\u{1fc4}', "\u{3ae}\u{3b9}"),
    ('\u{1fc6}', "\u{3b7}\u{342}"),
    ('\u{1fc7}', "\u{3b7}\u{342}\u{3b9}"),
    ('\u{1fcc}', "\u{3b7}\u{3b9}"),
    ('\u{1fd2}', "\u{3b9}\u{308}\u{300}"),
    ('\u{1fd3}', "\u{3b9}\u{308}\u{301}"),
    ('\u{1fd6}', "\u{3b9}\u{342}"),
    ('\u{1fd7}', "\u{3b9}\u{308}\u{342}"),
    ('\u{1fe2}', "\u{3c5}\u{308}\u{300}"),
    ('\u{1fe3}', "\u{3c5}\u{308}\u{301}"),
    ('\u{1fe4}', "\u{3c1}\u{313}"),
    ('\u{1fe6}', "\u{3c5}\u{342}"),
    ('\u{1fe7}', "\u{3c5}\u{308}\u{342}"),
    ('\u{1ff2}', "\u{1f7c}\u{3b9}"),
    ('\u{1ff3}', "\u{3c9}\u{3b9}"),
    ('\u{1ff4}', "\u{3ce}\u{3b9}"),
    ('\u{1ff6}', "\u{3c9}\u{342}"),
    ('\u{1ff7}', "\u{3c9}\u{342}\u{3b9}"),
    ('\u{1ffc}', "\u{3c9}\u{3b9}"),
    ('\u{fb00}', "ff"),
    ('\u{fb01}', "fi"),
    ('\u{fb02}', "fl"),
    ('\u{fb03}', "ffi"),
    ('\u{fb04}', "ffl"),
    ('\u{fb05}', "st"),
    ('\u{fb06}', "st"),
    ('\u{fb13}', "\u{574}\u{576}"),
    ('\u{fb14}', "\u{574}\u{565}"),
    ('\u{fb15}', "\u{574}\u{56b}"),
    ('\u{fb16}', "\u{57e}\u{576}"),
    ('\u{fb17}', "\u{574}\u{56d}"),
    ('\u{1df95}', "ss"),
];

/// Whether `c` is a mark, of General Category Mn, Mc or Me, which combines with the character
/// before it.
fn is_mark(c: char) -> bool {
    MARKS.partition_point(|&bound| bound <= u32::from(c)) % 2 == 1
}

/// The marks in the `DerivedGeneralCategory.txt` of Unicode 18 as `char::UNICODE_VERSION` has it,
/// General Category Mn, Mc or Me, as ranges in order: each range's first character, then the one
/// past its last.
const MARKS: &[u32] = &[
    0x300, 0x370, 0x483, 0x48a, 0x591, 0x5be, 0x5bf, 0x5c0, 0x5c1, 0x5c3, 0x5c4, 0x5c6, 0x5c7,
    0x5ca, 0x610, 0x61b, 0x64b, 0x660, 0x670, 0x671, 0x6d6, 0x6dd, 0x6df, 0x6e5, 0x6e7, 0x6e9,
    0x6ea, 0x6ee, 0x711, 0x712, 0x730, 0x74b, 0x7a6, 0x7b1, 0x7eb, 0x7f4, 0x7fd, 0x7fe, 0x816,
    0x81a, 0x81b, 0x824, 0x825, 0x828, 0x829, 0x82e, 0x859, 0x85c, 0x897, 0x8a0, 0x8ca, 0x8e2,
    0x8e3, 0x904, 0x93a, 0x93d, 0x93e, 0x950, 0x951, 0x958, 0x962, 0x964, 0x981, 0x984, 0x9bc,
    0x9bd, 0x9be, 0x9c5, 0x9c7, 0x9c9, 0x9cb, 0x9ce, 0x9d7, 0x9d8, 0x9e2, 0x9e4, 0x9fe, 0x9ff,
    0xa01, 0xa04, 0xa3c, 0xa3d, 0xa3e, 0xa43, 0xa47, 0xa49, 0xa4b, 0xa4e, 0xa51, 0xa52, 0xa70,
    0xa72, 0xa75, 0xa76, 0xa81, 0xa84, 0xabc, 0xabd, 0xabe, 0xac6, 0xac7, 0xaca, 0xacb, 0xace,
    0xae2, 0xae4, 0xafa, 0xb00, 0xb01, 0xb04, 0xb3c, 0xb3d, 0xb3e, 0xb45, 0xb47, 0xb49, 0xb4b,
    0xb4e, 0xb53, 0xb58, 0xb62, 0xb64, 0xb82, 0xb83, 0xbbe, 0xbc3, 0xbc6, 0xbc9, 0xbca, 0xbce,
    0xbd7, 0xbd8, 0xc00, 0xc05, 0xc3c, 0xc3d, 0xc3e, 0xc45, 0xc46, 0xc49, 0xc4a, 0xc4e, 0xc55,
    0xc57, 0xc62, 0xc64, 0xc81, 0xc84, 0xcbc, 0xcbd, 0xcbe, 0xcc5, 0xcc6, 0xcc9, 0xcca, 0xcce,
    0xcd5, 0xcd7, 0xce2, 0xce4, 0xcf3, 0xcf4, 0xd00, 0xd04, 0xd3b, 0xd3d, 0xd3e, 0xd45, 0xd46,
    0xd49, 0xd4a, 0xd4e, 0xd57, 0xd58, 0xd62, 0xd64, 0xd81, 0xd84, 0xdca, 0xdcb, 0xdcf, 0xdd5,
    0xdd6, 0xdd7, 0xdd8, 0xde0, 0xdf2, 0xdf4, 0xe31, 0xe32, 0xe34, 0xe3b, 0xe47, 0xe4f, 0xeb1,
    0xeb2, 0xeb4, 0xebd, 0xec8, 0xecf, 0xf18, 0xf1a, 0xf35, 0xf36, 0xf37, 0xf38, 0xf39, 0xf3a,
    0xf3e, 0xf40, 0xf71, 0xf85, 0xf86, 0xf88, 0xf8d, 0xf98, 0xf99, 0xfbd, 0xfc6, 0xfc7, 0x102b,
    0x103f, 0x1056, 0x105a, 0x105e, 0x1061, 0x1062, 0x1065, 0x1067, 0x106e, 0x1071, 0x1075, 0x1082,
    0x108e, 0x108f, 0x1090, 0x109a, 0x109e, 0x135d, 0x1360, 0x1712, 0x1716, 0x1732, 0x1735, 0x1752,
    0x1754, 0x1772, 0x1774, 0x17b4, 0x17d4, 0x17dd, 0x17de, 0x180b, 0x180e, 0x180f, 0x1810, 0x1885,
    0x1887, 0x18a9, 0x18aa, 0x1920, 0x192c, 0x1930, 0x193c, 0x1a17, 0x1a1c, 0x1a55, 0x1a5f, 0x1a60,
    0x1a7d, 0x1a7f, 0x1a80, 0x1ab0, 0x1af1, 0x1b00, 0x1b05, 0x1b34, 0x1b45, 0x1b6b, 0x1b74, 0x1b80,
    0x1b83, 0x1ba1, 0x1bae, 0x1be6, 0x1bf4, 0x1c24, 0x1c38, 0x1cd0, 0x1cd3, 0x1cd4, 0x1ce9, 0x1ced,
    0x1cee, 0x1cf4, 0x1cf5, 0x1cf7, 0x1cfa, 0x1dc0, 0x1e00, 0x20d0, 0x20f1, 0x2cef, 0x2cf2, 0x2d7f,
    0x2d80, 0x2de0, 0x2e00, 0x302a, 0x3030, 0x3099, 0x309b, 0xa66f, 0xa673, 0xa674, 0xa67e, 0xa69e,
    0xa6a0, 0xa6f0, 0xa6f2, 0xa802, 0xa803, 0xa806, 0xa807, 0xa80b, 0xa80c, 0xa823, 0xa828, 0xa82c,
    0xa82d, 0xa880, 0xa882, 0xa8b4, 0xa8c6, 0xa8e0, 0xa8f2, 0xa8ff, 0xa900, 0xa926, 0xa92e, 0xa947,
    0xa954, 0xa980, 0xa984, 0xa9b3, 0xa9c1, 0xa9e5, 0xa9e6, 0xaa29, 0xaa37, 0xaa43, 0xaa44, 0xaa4c,
    0xaa4e, 0xaa7b, 0xaa7e, 0xaab0, 0xaab1, 0xaab2, 0xaab5, 0xaab7, 0xaab9, 0xaabe, 0xaac0, 0xaac1,
    0xaac2, 0xaaeb, 0xaaf0, 0xaaf5, 0xaaf7, 0xabe3, 0xabeb, 0xabec, 0xabee, 0xfb1e, 0xfb1f, 0xfe00,
    0xfe10, 0xfe20, 0xfe30, 0x101fd, 0x101fe, 0x102e0, 0x102e1, 0x10376, 0x1037b, 0x10a01, 0x10a04,
    0x10a05, 0x10a07, 0x10a0c, 0x10a10, 0x10a38, 0x10a3b, 0x10a3f, 0x10a40, 0x10ae5, 0x10ae7,
    0x10d24, 0x10d28, 0x10d69, 0x10d6e, 0x10eab, 0x10ead, 0x10ecb, 0x10ed0, 0x10ef0, 0x10f00,
    0x10f46, 0x10f51, 0x10f82, 0x10f86, 0x11000, 0x11003, 0x11038, 0x11047, 0x11070, 0x11071,
    0x11073, 0x11075, 0x1107f, 0x11083, 0x110b0, 0x110bb, 0x110c2, 0x110c3, 0x11100, 0x11103,
    0x11127, 0x11135, 0x11145, 0x11147, 0x11173, 0x11174, 0x11180, 0x11183, 0x111b3, 0x111c1,
    0x111c9, 0x111cd, 0x111ce, 0x111d0, 0x1122c, 0x11238, 0x1123e, 0x1123f, 0x11241, 0x11242,
    0x112df, 0x112eb, 0x11300, 0x11304, 0x1133b, 0x1133d, 0x1133e, 0x11345, 0x11347, 0x11349,
    0x1134b, 0x1134e, 0x11357, 0x11358, 0x11362, 0x11364, 0x11366, 0x1136d, 0x11370, 0x11375,
    0x113b8, 0x113c1, 0x113c2, 0x113c3, 0x113c5, 0x113c6, 0x113c7, 0x113cb, 0x113cc, 0x113d1,
    0x113d2, 0x113d3, 0x113e1, 0x113e3, 0x11435, 0x11447, 0x1145e, 0x1145f, 0x114b0, 0x114c4,
    0x115af, 0x115b6, 0x115b8, 0x115c1, 0x115dc, 0x115de, 0x11630, 0x11641, 0x116ab, 0x116b8,
    0x1171d, 0x1172c, 0x1182c, 0x1183b, 0x11930, 0x11936, 0x11937, 0x11939, 0x1193b, 0x1193f,
    0x11940, 0x11941, 0x11942, 0x11944, 0x119d1, 0x119d8, 0x119da, 0x119e1, 0x119e4, 0x119e5,
    0x11a01, 0x11a0b, 0x11a33, 0x11a3a, 0x11a3b, 0x11a3f, 0x11a47, 0x11a48, 0x11a51, 0x11a5c,
    0x11a8a, 0x11a9a, 0x11b60, 0x11b68, 0x11c2f, 0x11c37, 0x11c38, 0x11c40, 0x11c92, 0x11ca8,
    0x11ca9, 0x11cb7, 0x11d31, 0x11d37, 0x11d3a, 0x11d3b, 0x11d3c, 0x11d3e, 0x11d3f, 0x11d46,
    0x11d47, 0x11d48, 0x11d8a, 0x11d8f, 0x11d90, 0x11d92, 0x11d93, 0x11d98, 0x11df0, 0x11df1,
    0x11ef3, 0x11ef7, 0x11f00, 0x11f02, 0x11f03, 0x11f04, 0x11f34, 0x11f3b, 0x11f3e, 0x11f43,
    0x11f5a, 0x11f5b, 0x13440, 0x13441, 0x13447, 0x13456, 0x1611e, 0x16130, 0x16af0, 0x16af5,
    0x16b30, 0x16b37, 0x16f4f, 0x16f50, 0x16f51, 0x16f88, 0x16f8f, 0x16f93, 0x16fe4, 0x16fe5,
    0x16ff0, 0x16ff2, 0x1bc9d, 0x1bc9f, 0x1cf00, 0x1cf2e, 0x1cf30, 0x1cf47, 0x1d127, 0x1d129,
    0x1d165, 0x1d16a, 0x1d16d, 0x1d173, 0x1d17b, 0x1d183, 0x1d185, 0x1d18c, 0x1d1aa, 0x1d1ae,
    0x1d242, 0x1d245, 0x1d250, 0x1d253, 0x1d25b, 0x1d25d, 0x1d25f, 0x1d260, 0x1d280, 0x1d282,
    0x1da00, 0x1da37, 0x1da3b, 0x1da6d, 0x1da75, 0x1da76, 0x1da84, 0x1da85, 0x1da9b, 0x1daa0,
    0x1daa1, 0x1dab0, 0x1e000, 0x1e007, 0x1e008, 0x1e019, 0x1e01b, 0x1e022, 0x1e023, 0x1e025,
    0x1e026, 0x1e02b, 0x1e08f, 0x1e090, 0x1e130, 0x1e137, 0x1e2ae, 0x1e2af, 0x1e2ec, 0x1e2f0,
    0x1e4ec, 0x1e4f0, 0x1e5ee, 0x1e5f0, 0x1e6e3, 0x1e6e4, 0x1e6e6, 0x1e6e7, 0x1e6ee, 0x1e6f0,
    0x1e6f5, 0x1e6f6, 0x1e8d0, 0x1e8d7, 0x1e944, 0x1e94b, 0xe0100, 0xe01f0,
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::answering::NOTE_BYTES;
    use easl_desktop::Kind;
    use serde_json::{Value, json};

    fn board(board: &str, objects: Vec<Value>) -> Scene {
        let snapshot =
            json!({"board": board, "root": "/fixture", "revision": 1, "objects": objects});
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    fn object(id: &str, kind: &str, [x, y]: [f64; 2], props: Value) -> Value {
        json!({
            "id": id, "type": kind, "rev": 1, "z": 1,
            "frame": {"x": x, "y": y, "w": 300, "h": 200},
            "props": props,
        })
    }

    fn fixture() -> Scene {
        board(
            "brd_find",
            vec![
                object(
                    "obj_train",
                    "group",
                    [0., 0.],
                    json!({
                        "title": "Release train", "members": ["obj_check", "obj_build"],
                    }),
                ),
                object(
                    "obj_check",
                    "note",
                    [400., 0.],
                    json!({
                        "title": "Deploy checklist", "markdown": "# Steps\n- tag the release\n- ship it",
                    }),
                ),
                object(
                    "obj_build",
                    "terminal",
                    [0., 300.],
                    json!({
                        "name": "Builder", "command": ["cargo", "build"], "agent": {"model": "opus-ink"},
                    }),
                ),
                object(
                    "obj_redeploy",
                    "note",
                    [800., 0.],
                    json!({"title": "Redeploy notes"}),
                ),
                object(
                    "obj_later",
                    "note",
                    [0., 600.],
                    json!({"title": "Notes for deploy day"}),
                ),
                object(
                    "obj_ask",
                    "question",
                    [400., 300.],
                    json!({
                        "question": "Ship the train?", "status": "open", "asker": {"name": "Planner"},
                    }),
                ),
                object(
                    "obj_box",
                    "shape",
                    [800., 600.],
                    json!({"kind": "rect", "text": "zebra crossing"}),
                ),
            ],
        )
    }

    fn titles(find: &Find, scene: &Scene) -> Vec<String> {
        find.matches
            .iter()
            .map(|found| scene.objects[found.index].title().to_owned())
            .collect()
    }

    fn typed(find: &mut Find, scene: &Scene, query: &str) {
        find.query.set(query.into());
        find.refilter(scene, None);
    }

    #[test]
    fn go_to_offers_one_source_destination_only_on_a_writable_open_board() {
        let mut scene = fixture();
        let mut find = Find::with_mode(&scene, Some(GoTo { prior: None, files: Files::LineOnly, code: CodeOpening::Idle }));
        for (query, path, line) in [
            ("src/lib.rs:27", "src/lib.rs", 27),
            ("src/my file.rs:42:5", "src/my file.rs", 42),
            (r"C:\repo\src\lib.rs:7", r"C:\repo\src\lib.rs", 7),
            ("justfile:1", "justfile", 1),
            ("makefile:1", "makefile", 1),
        ] {
            typed(&mut find, &scene, query);
            assert_eq!(find.source(&scene), Some((path, Some(line..=line))));
            assert_eq!(find.found, 1);
            assert!(find.current(&scene).is_none());
        }
        for query in ["src/lib.rs:0", "https://example.test:443", "deploy"] {
            typed(&mut find, &scene, query);
            assert_eq!(find.source(&scene), None, "{query}");
        }
        assert_eq!(find.current(&scene).unwrap().id, "obj_check");
        typed(&mut find, &scene, "src/lib.rs:27");
        scene.closed = true;
        find.reindex(&scene, None);
        assert_eq!(find.found, 0);

        scene.closed = false;
        let mut read_only = Find::with_mode(&scene, Some(GoTo { prior: None, files: Files::Disabled, code: CodeOpening::Idle }));
        typed(&mut read_only, &scene, "src/lib.rs:27");
        assert_eq!(read_only.found, 0);
    }

    #[test]
    fn code_picker_only_offers_host_paths_with_optional_line_bounds() {
        let mut scene = fixture();
        let mut find = Find::with_mode(&scene, Some(GoTo { prior: None, files: Files::Picker, code: CodeOpening::Idle }));
        for (query, path, range) in [
            ("  justfile  ", "justfile", None),
            ("/repo/src/my file.rs", "/repo/src/my file.rs", None),
            ("src/lib.rs:7", "src/lib.rs", Some(7..=7)),
            ("./src/lib.rs:7-12", "./src/lib.rs", Some(7..=12)),
        ] {
            typed(&mut find, &scene, query);
            assert!(matches!(find.destination(&scene, 0), Some(Destination::Code(actual, bounds))
                if actual == path && bounds == range), "{query}");
        }
        for query in ["", "https://example.test", "host:/file", r"C:\repo\file.rs", "file:", "file:0",
            "file:2-1", "file:1-0", "file:1-", "file:1:2", "file:1-2-3", "file:+1", "file\0.rs"]
        {
            typed(&mut find, &scene, query);
            assert!(find.destination(&scene, 0).is_none(), "{query:?}");
        }
        scene.closed = true;
        typed(&mut find, &scene, "justfile:2-5");
        assert!(find.destination(&scene, 0).is_none());
    }

    #[test]
    fn explicit_extensionless_locations_do_not_become_prose_links() {
        use super::super::content_links::{file_line, links};
        for name in ["justfile:1", "makefile:1"] {
            assert!(explicit_file_line(name).is_some());
            assert!(file_line(name).is_none());
            for code in [false, true] {
                let text = format!("see {name} or src/main.rs:1");
                assert_eq!(links(&text, code).collect::<Vec<_>>(), ["src/main.rs:1"]);
            }
        }
    }

    #[cfg(target_os = "linux")]
    mod viewer_tests {
        use super::*;
        use super::super::super::{
            Availability, shortcuts_config::Action, terminal_view::tests::record_terminal,
            tests::{press_viewer_key, with_keyboard_board},
        };
        use easl_desktop::{EditOutcome, Follower, Link};
        use gpui::{EntityInputHandler, KeyDownEvent, KeyUpEvent};

        fn note() -> Value {
            object("obj_origin", "note", [0., 0.], json!({"title":"Origin"}))
        }

        fn terminal() -> Value {
            object("obj_terminal", "terminal", [900., 200.], json!({"title":"Terminal"}))
        }

        fn code_host(viewer: &mut Viewer) -> impl Future<Output = ()> + use<> {
            let mut follower = Follower::new(Link::Socket("/fixture/host.sock".into()));
            let (_updates, host, _answers, worker) = follower.connect(viewer.target.clone());
            viewer.host = Some(host);
            worker
        }

        fn pending_code(viewer: &Viewer) -> u64 {
            let CodeOpening::Checking { request, .. } = viewer.find.as_ref().unwrap().go_to.as_ref().unwrap().code
            else { panic!("no code validation pending") };
            request
        }

        fn replace_scene(viewer: &mut Viewer, window: &Window, objects: Vec<Value>) {
            let mut next = board("brd_keyboard", objects);
            let old = viewer.scene.as_ref().unwrap();
            next.opening = old.opening.clone();
            next.epoch = old.epoch;
            viewer.install(next, viewer.viewport(window));
        }

        #[test]
        fn go_to_keeps_repeating_letters_out_of_a_terminal_after_a_mouse_handoff() {
            with_keyboard_board(json!([terminal()]), |cx, handle| {
                handle.update(cx, |viewer, window, cx| {
                    let letter = Keystroke { key: "t".into(), key_char: Some("t".into()), ..Default::default() };
                    let down = |viewer: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>, is_held| {
                        viewer.key_down(&KeyDownEvent {
                            keystroke: letter.clone(), native_key_code: Some(28), is_held,
                            prefer_character_input: false,
                        }, window, cx);
                    };
                    let (input, _stopped) = record_terminal(viewer, "obj_terminal");
                    for commit in [false, true] {
                        viewer.selection.select("obj_terminal");
                        viewer.terminals.focus("obj_terminal".into());
                        assert!(viewer.open_go_to(window, cx));
                        down(viewer, window, cx, false);
                        assert!(viewer.find_text(None, "t"));
                        down(viewer, window, cx, true);
                        assert!(viewer.find_text(None, "t"));
                        assert_eq!(viewer.find.as_ref().unwrap().query().text(), "tt");
                        if commit {
                            viewer.find_text(Some(0..2), "terminal");
                            let find = viewer.find.as_ref().unwrap();
                            let destination = find.destination(viewer.scene.as_ref().unwrap(), 0).unwrap();
                            viewer.choose_destination(find.session, &destination, window, cx);
                        } else {
                            viewer.dismiss_find();
                        }
                        assert!(viewer.find.is_none());
                        assert_eq!(viewer.terminals.typing(), Some("obj_terminal"));
                        down(viewer, window, cx, true);
                        assert!(input.try_recv().is_none());
                        viewer.key_up(&KeyUpEvent { keystroke: letter.clone(), native_key_code: Some(28) }, window, cx);
                        down(viewer, window, cx, false);
                        down(viewer, window, cx, true);
                        assert_eq!(input.try_recv().as_deref(), Some(b"t".as_slice()));
                        assert_eq!(input.try_recv().as_deref(), Some(b"t".as_slice()));
                    }
                }).unwrap();
            });
        }

        #[test]
        fn go_to_rebinding_does_not_intercept_prompt_word_motion_repeats() {
            with_keyboard_board(json!([note()]), |cx, handle| {
                handle.update(cx, |viewer, window, cx| {
                    let keystroke = Keystroke::parse("ctrl-left").unwrap();
                    viewer.shortcuts.rebind_for_test(Action::GoTo, &keystroke);
                    viewer.focus_composer(window, cx);
                    viewer.replace_text_in_range(None, "one two three four", window, cx);
                    for (index, expected) in [
                        ("one two three |four", 14),
                        ("one two |three four", 8),
                        ("one |two three four", 4),
                    ].into_iter().enumerate() {
                        viewer.key_down(&KeyDownEvent {
                            keystroke: keystroke.clone(), native_key_code: Some(113), is_held: index != 0,
                            prefer_character_input: false,
                        }, window, cx);
                        assert!(viewer.find.is_none());
                        let range = viewer.selected_text_range(false, window, cx).unwrap().range;
                        assert_eq!(range, expected.1..expected.1, "{}", expected.0);
                    }
                }).unwrap();
            });
        }

        #[test]
        fn go_to_row_click_does_not_select_or_type_in_the_replacement_terminal() {
            with_keyboard_board(json!([note(), terminal()]), |cx, handle| {
                handle.update(cx, |viewer, window, cx| {
                    let (_input, _stopped) = record_terminal(viewer, "obj_terminal");
                    assert!(viewer.open_go_to(window, cx));
                    let find = viewer.find.as_ref().unwrap();
                    let session = find.session;
                    let stale = find.destination(viewer.scene.as_ref().unwrap(), 0).unwrap();
                    assert!(matches!(&stale, Destination::Tile(id) if id == "obj_origin"));
                    replace_scene(viewer, window, vec![terminal()]);
                    let find = viewer.find.as_ref().unwrap();
                    assert_eq!(find.current(viewer.scene.as_ref().unwrap()).unwrap().id, "obj_terminal");
                    let terminal = find.destination(viewer.scene.as_ref().unwrap(), 0).unwrap();
                    viewer.choose_destination(session, &stale, window, cx);
                    assert_eq!(viewer.selection.single(), None);
                    assert_eq!(viewer.terminals.typing(), None);
                    viewer.dismiss_find();
                    assert!(viewer.open_go_to(window, cx));
                    viewer.choose_destination(session, &terminal, window, cx);
                    assert_eq!(viewer.selection.single(), None);
                    assert_eq!(viewer.terminals.typing(), None);
                    viewer.choose_found(0, window, cx);
                    assert_eq!(viewer.terminals.typing(), Some("obj_terminal"));
                }).unwrap();
            });
        }

        #[test]
        fn go_to_jumps_on_a_closed_capture_without_offering_code() {
            with_keyboard_board(json!([note()]), |cx, handle| {
                handle.update(cx, |viewer, window, cx| {
                    viewer.availability = Availability::Captured;
                    viewer.scene.as_mut().unwrap().closed = true;
                    assert!(viewer.open_go_to(window, cx));
                    viewer.find_text(None, "justfile:1");
                    assert_eq!(viewer.find.as_ref().unwrap().found, 0);
                    viewer.choose_found(0, window, cx);
                    assert!(!viewer.edits.busy());
                    viewer.dismiss_find();
                    assert!(viewer.open_go_to(window, cx));
                    viewer.choose_found(0, window, cx);
                    assert_eq!(viewer.selection.single(), Some("obj_origin"));
                    assert!(viewer.find.is_none());
                }).unwrap();
            });
        }

        #[test]
        fn go_to_needs_a_validated_file_and_line_even_to_reuse_a_code_tile() {
            let code = object("obj_code", "code", [900., 200.], json!({"path":"justfile"}));
            with_keyboard_board(json!([note(), code]), |cx, handle| {
                handle.update(cx, |viewer, window, cx| {
                    let _worker = code_host(viewer);
                    let epoch = viewer.scene.as_ref().unwrap().epoch;
                    viewer.selection.select("obj_origin");
                    for (query, valid) in [("makefile:1", false), ("justfile:2", false), ("justfile:1", true)] {
                        assert!(viewer.open_go_to(window, cx));
                        assert!(viewer.find_text(None, query));
                        viewer.choose_found(0, window, cx);
                        let request = pending_code(viewer);
                        let location = if valid {
                            Ok(CodeLocation {
                                path: "/fixture/justfile".into(),
                                matches: Some([("obj_code".into(), 1)].into()),
                            })
                        } else {
                            Err(TransportError::Unsent)
                        };
                        viewer.checked_go_to_code(epoch, request, location, window, cx);
                        assert!(!viewer.edits.busy());
                        if !valid {
                            assert_eq!(viewer.selection.single(), Some("obj_origin"));
                            assert!(matches!(viewer.find.as_ref().unwrap().go_to.as_ref().unwrap().code, CodeOpening::Unavailable(None)));
                            viewer.dismiss_find();
                        }
                    }
                    assert!(viewer.find.is_none());
                    assert_eq!(viewer.selection.single(), Some("obj_code"));
                }).unwrap();
            });
        }

        #[test]
        fn go_to_uses_the_first_visible_current_match_even_when_the_host_path_is_canonical() {
            let mut refused = object("obj_refused", "code", [600., 200.], json!({
                "path": "../fixture/justfile", "root": "/unrelated",
            }));
            refused["z"] = json!(2);
            let mut stale = object("obj_stale", "code", [800., 200.], json!({"path":"./justfile"}));
            stale["z"] = json!(3);
            stale["rev"] = json!(2);
            let mut hidden = object("obj_hidden", "code", [900., 200.], json!({"path":"justfile"}));
            hidden["z"] = json!(4);
            hidden["frame"]["w"] = json!(0);
            let mut code = object("obj_code", "code", [1000., 200.], json!({"path":"./justfile"}));
            code["z"] = json!(5);
            let mut later = object("obj_later", "code", [1400., 200.], json!({"path":"justfile"}));
            later["z"] = json!(6);
            with_keyboard_board(json!([note(), refused, stale, hidden, code, later]), |cx, handle| {
                handle.update(cx, |viewer, window, cx| {
                    viewer.scene.as_mut().unwrap().root = "/fixture".into();
                    let _worker = code_host(viewer);
                    let epoch = viewer.scene.as_ref().unwrap().epoch;
                    for (query, authorized) in [("justfile:1", "/fixture/justfile"), ("./justfile:1", "/real/justfile")] {
                        viewer.selection.select("obj_origin");
                        assert!(viewer.open_go_to(window, cx));
                        assert!(viewer.find_text(None, query));
                        viewer.choose_found(0, window, cx);
                        let request = pending_code(viewer);
                        let location = CodeLocation {
                            path: authorized.into(),
                            matches: Some([
                                ("obj_later".into(), 1), ("obj_code".into(), 1),
                                ("obj_hidden".into(), 1), ("obj_stale".into(), 1),
                            ].into()),
                        };
                        viewer.checked_go_to_code(epoch, request, Ok(location), window, cx);
                        assert_eq!(viewer.selection.single(), Some("obj_code"), "{query}");
                        assert!(!viewer.edits.busy(), "{query} submitted a write");
                        assert!(viewer.find.is_none());
                    }
                }).unwrap();
            });
        }

        #[test]
        fn code_picker_ignores_verdicts_for_replaced_queries_and_openings() {
            with_keyboard_board(json!([note()]), |cx, handle| {
                handle.update(cx, |viewer, window, cx| {
                    let _worker = code_host(viewer);
                    viewer.availability = Availability::Captured;
                    assert!(!viewer.open_code_picker(window, cx));
                    viewer.availability = Availability::Live;
                    let epoch = viewer.scene.as_ref().unwrap().epoch;
                    viewer.selection.select("obj_origin");
                    assert!(viewer.open_code_picker(window, cx));
                    assert!(viewer.find_text(None, "justfile"));
                    viewer.choose_found(0, window, cx);
                    let first = pending_code(viewer);
                    assert!(viewer.find_text(Some(0..8), "lib.rs:1-2"));
                    viewer.choose_found(0, window, cx);
                    let second = pending_code(viewer);
                    let verdict = || Ok(CodeLocation { path: "/fixture/source".into(), matches: Some(HashMap::new()) });
                    viewer.checked_go_to_code(epoch, first, verdict(), window, cx);
                    assert!(!viewer.edits.busy());
                    viewer.scene.as_mut().unwrap().epoch += 1;
                    viewer.checked_go_to_code(epoch, second, verdict(), window, cx);
                    assert!(!viewer.edits.busy());
                    assert_eq!(viewer.selection.single(), Some("obj_origin"));
                }).unwrap();
            });
        }

        #[test]
        fn go_to_revalidates_after_a_stale_code_match_and_never_creates_on_repeated_mismatch() {
            let code = object("obj_code", "code", [900., 200.], json!({"path":"justfile"}));
            with_keyboard_board(json!([note(), code]), |cx, handle| {
                handle.update(cx, |viewer, window, cx| {
                    let _worker = code_host(viewer);
                    let epoch = viewer.scene.as_ref().unwrap().epoch;
                    let verdict = |rev| Ok(CodeLocation {
                        path: "/fixture/justfile".into(),
                        matches: Some([("obj_code".into(), rev)].into()),
                    });
                    for (next, enough) in [(2, false), (3, true)] {
                        viewer.selection.select("obj_origin");
                        assert!(viewer.open_go_to(window, cx));
                        assert!(viewer.find_text(None, "justfile:1"));
                        viewer.choose_found(0, window, cx);
                        let first = pending_code(viewer);
                        viewer.checked_go_to_code(epoch, first, verdict(next), window, cx);
                        assert_eq!(viewer.selection.single(), Some("obj_origin"));
                        assert!(!viewer.edits.busy(), "a stale match must not submit a create");
                        let retry = pending_code(viewer);
                        let mut moved = object("obj_code", "code", [1100., 200.], json!({"path":"justfile"}));
                        moved["rev"] = json!(next);
                        replace_scene(viewer, window, vec![note(), moved]);
                        viewer.checked_go_to_code(epoch, retry, verdict(if enough { next } else { next + 1 }), window, cx);
                        assert!(!viewer.edits.busy());
                        if enough {
                            assert_eq!(viewer.selection.single(), Some("obj_code"));
                            assert!(viewer.find.is_none());
                        } else {
                            assert_eq!(viewer.selection.single(), Some("obj_origin"));
                            assert!(matches!(viewer.find.as_ref().unwrap().go_to.as_ref().unwrap().code, CodeOpening::Unavailable(None)));
                            viewer.dismiss_find();
                        }
                    }
                }).unwrap();
            });
        }

        #[test]
        fn go_to_requires_a_host_upgrade_after_a_path_only_verdict() {
            let code = object("obj_code", "code", [900., 200.], json!({"path":"justfile"}));
            with_keyboard_board(json!([note(), code]), |cx, handle| {
                handle.update(cx, |viewer, window, cx| {
                    let _worker = code_host(viewer);
                    let epoch = viewer.scene.as_ref().unwrap().epoch;
                    viewer.selection.select("obj_origin");
                    assert!(viewer.open_go_to(window, cx));
                    assert!(viewer.find_text(None, "justfile:1"));
                    for _ in 0..2 {
                        viewer.choose_found(0, window, cx);
                        let request = pending_code(viewer);
                        let reply = Ok(CodeLocation { path: "/fixture/justfile".into(), matches: None });
                        viewer.checked_go_to_code(epoch, request, reply, window, cx);
                        assert_eq!(viewer.selection.single(), Some("obj_origin"));
                        assert!(!viewer.edits.busy());
                        assert!(viewer.find.as_ref().unwrap().go_to.as_ref().unwrap().code.detail().contains("Upgrade the host"));
                    }
                }).unwrap();
            });
        }

        #[test]
        fn code_picker_explains_legacy_location_refusals_without_creating_a_tile() {
            with_keyboard_board(json!([note()]), |cx, handle| {
                handle.update(cx, |viewer, window, cx| {
                    let _worker = code_host(viewer);
                    let epoch = viewer.scene.as_ref().unwrap().epoch;
                    for (path, code, message, expected) in [
                        ("justfile", "invalid_params", "missing line; code.validate_location takes board", "Unavailable. Upgrade the host."),
                        ("justfile:2-3", "invalid_params", "unknown param endLine; code.validate_location takes board", "Unavailable. Upgrade the host."),
                        ("missing.rs", "not_found", "File does not exist\nHost diagnostic", "File does not exist"),
                        ("binary.rs", "unreadable", "Source file is not text", "Source file is not text"),
                    ] {
                        assert!(viewer.open_code_picker(window, cx));
                        assert!(viewer.find_text(None, path));
                        viewer.choose_found(0, window, cx);
                        let request = pending_code(viewer);
                        viewer.checked_go_to_code(epoch, request, Err(TransportError::Server {
                            code: code.into(),
                            message: message.into(),
                        }), window, cx);
                        assert_eq!(viewer.find.as_ref().unwrap().go_to.as_ref().unwrap().code.detail(), expected);
                        assert!(!viewer.edits.busy());
                        viewer.dismiss_find();
                    }
                }).unwrap();
            });
        }

        #[test]
        fn go_to_conflict_reuses_the_winning_tile_without_submitting_another_create() {
            with_keyboard_board(json!([note()]), |cx, handle| {
                handle.update(cx, |viewer, window, cx| {
                    let _worker = code_host(viewer);
                    let epoch = viewer.scene.as_ref().unwrap().epoch;
                    viewer.selection.select("obj_origin");
                    for winner in [None, Some(("obj_winner", 1))] {
                        assert!(viewer.open_go_to(window, cx));
                        assert!(viewer.find_text(None, "justfile:2"));
                        viewer.choose_found(0, window, cx);
                        let request = pending_code(viewer);
                        let verdict = |matches| Ok(CodeLocation { path: "/fixture/justfile".into(), matches: Some(matches) });
                        viewer.checked_go_to_code(epoch, request, verdict(HashMap::new()), window, cx);
                        assert!(viewer.edits.busy());

                        if let Some((id, _)) = winner {
                            replace_scene(viewer, window, vec![note(), object(id, "code", [900., 200.], json!({
                                "path": "justfile", "range": {"start": 2, "end": 2}
                            }))]);
                        }
                        let finished = viewer.edits.finish(Err(TransportError::Server {
                            code: "conflict".into(), message: "board changed".into(),
                        }));
                        viewer.finish_edit(finished);
                        assert_eq!(viewer.selection.single(), Some("obj_origin"));
                        let retry = pending_code(viewer);
                        let matches = winner.into_iter().map(|(id, rev)| (id.to_owned(), rev)).collect();
                        viewer.checked_go_to_code(epoch, retry, verdict(matches), window, cx);
                        assert!(!viewer.edits.busy());
                        if let Some((id, _)) = winner {
                            assert!(viewer.find.is_none());
                            assert_eq!(viewer.selection.single(), Some(id));
                        } else {
                            assert_eq!(viewer.selection.single(), Some("obj_origin"));
                            viewer.dismiss_find();
                        }
                    }
                    press_viewer_key(viewer, window, cx, "ctrl-[");
                    assert_eq!(viewer.selection.single(), Some("obj_origin"));
                }).unwrap();
            });
        }

        #[test]
        fn go_to_new_code_restores_its_origin_and_late_replies_leave_new_owners_alone() {
            with_keyboard_board(json!([note(), terminal()]), |cx, handle| {
                handle.update(cx, |viewer, window, cx| {
                    let _worker = code_host(viewer);
                    let epoch = viewer.scene.as_ref().unwrap().epoch;
                    viewer.selection.select("obj_origin");
                    for (n, (has_history, late)) in [(false, false), (true, false), (true, true)].into_iter().enumerate() {
                        if has_history {
                            viewer.show_link_target("obj_terminal", Frame { x: 900., y: 200., w: 300., h: 200. }, window);
                        }
                        let origin = viewer.selection.single().unwrap().to_owned();
                        let camera = viewer.camera;
                        assert!(viewer.open_go_to(window, cx));
                        assert!(viewer.find_text(None, &format!("path{n}.rs:1")));
                        viewer.choose_found(0, window, cx);
                        let request = pending_code(viewer);
                        let location = CodeLocation { path: format!("/fixture/path{n}.rs"), matches: Some(HashMap::new()) };
                        viewer.checked_go_to_code(epoch, request, Ok(location), window, cx);
                        assert!(viewer.edits.busy());
                        if late {
                            viewer.dismiss_find();
                            viewer.show_link_target("obj_origin", Frame { x: 0., y: 0., w: 300., h: 200. }, window);
                            viewer.focus_composer(window, cx);
                            viewer.replace_text_in_range(None, "draft", window, cx);
                        }
                        replace_scene(viewer, window, vec![note(), terminal(), object(
                            "obj_created", "code", [1800., 200.], json!({"path":format!("path{n}.rs")}),
                        )]);
                        let finished = viewer.edits.finish(Ok(EditOutcome::Created("obj_created".into())));
                        viewer.finish_edit(finished);
                        if late {
                            assert_eq!(viewer.selection.single(), Some("obj_origin"));
                            assert!(viewer.composer.focused());
                            assert_eq!(viewer.composer.text(), "draft");
                        } else {
                            assert_eq!(viewer.selection.single(), Some("obj_created"));
                            let landing = viewer.camera;
                            press_viewer_key(viewer, window, cx, "ctrl-[");
                            assert_eq!(viewer.selection.single(), Some(origin.as_str()));
                            assert_eq!((viewer.camera.offset, viewer.camera.zoom()), (camera.offset, camera.zoom()));
                            press_viewer_key(viewer, window, cx, "ctrl-]");
                            assert_eq!(viewer.selection.single(), Some("obj_created"));
                            assert_eq!((viewer.camera.offset, viewer.camera.zoom()), (landing.offset, landing.zoom()));
                            assert_eq!(viewer.terminals.typing(), None);
                        }
                    }
                }).unwrap();
            });
        }
    }

    #[test]
    fn keys_type_into_the_query_altgr_included_and_ctrl_alt_chords_are_not_finds() {
        let scene = fixture();
        let mut find = Find::new(&scene);
        let types = |text: &str| Keystroke {
            modifiers: Default::default(),
            key: text.into(),
            key_char: Some(text.into()),
        };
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
        // A key that types leaves its text to the platform, which commits it.
        for c in ["d", "e", "p", "l", "o"] {
            assert_eq!(find.key(&scene, &types(c)), Some(FindKey::Input));
            assert!(find.type_text(&scene, None, c));
        }
        assert_eq!(titles(&find, &scene)[0], "Deploy checklist");
        assert_eq!(
            find.key(&scene, &Keystroke::parse("ctrl-n").unwrap()),
            Some(FindKey::Changed)
        );
        assert_eq!(find.cursor, 1);
        // As GPUI reports it, AltGr is a Ctrl+Alt chord, which Find leaves alone; as a field takes
        // it, a key that types. Neither moves as Ctrl+P does.
        let event = altgr("p", "¶");
        assert_eq!(find.key(&scene, &event.keystroke), None);
        assert_eq!(
            find.key(&scene, &crate::answering::typed_key(&event)),
            Some(FindKey::Input)
        );
        assert_eq!((find.query.text(), find.cursor), ("deplo", 1));
        assert!(find.type_text(&scene, None, "¶"));
        assert_eq!(find.query.text(), "deplo¶");
        assert!(titles(&find, &scene).is_empty());
        // A control character is no text.
        assert!(!find.type_text(&scene, None, "\r"));
        assert_eq!(
            find.key(&scene, &Keystroke::parse("backspace").unwrap()),
            Some(FindKey::Changed)
        );
        assert_eq!(find.query.text(), "deplo");
        assert_eq!(
            find.key(&scene, &Keystroke::parse("enter").unwrap()),
            Some(FindKey::Choose)
        );
        assert_eq!(
            find.key(&scene, &Keystroke::parse("escape").unwrap()),
            Some(FindKey::Close)
        );
    }

    #[test]
    fn the_query_edits_at_its_caret_copies_cuts_and_pastes_its_first_line() {
        let scene = fixture();
        let mut find = Find::new(&scene);
        let key = |find: &mut Find, chord: &'static str| {
            find.key(&scene, &Keystroke::parse(chord).unwrap())
        };
        typed(&mut find, &scene, "zebra");
        assert_eq!(key(&mut find, "home"), Some(FindKey::Changed));
        assert!(find.type_text(&scene, None, "x"));
        assert!(titles(&find, &scene).is_empty());
        assert_eq!(key(&mut find, "backspace"), Some(FindKey::Changed));
        assert_eq!(find.current(&scene).unwrap().id, "obj_box");
        assert_eq!(key(&mut find, "up"), Some(FindKey::Changed));
        assert_eq!(find.query.text(), "zebra", "Up moves through the list");
        assert_eq!(key(&mut find, "ctrl-a"), Some(FindKey::Changed));
        assert_eq!(
            key(&mut find, "ctrl-c"),
            Some(FindKey::Copy("zebra".into()))
        );
        let Some(FindKey::Cut(text, cut)) = key(&mut find, "ctrl-x") else {
            panic!("Ctrl+X cuts");
        };
        assert_eq!(text, "zebra");
        assert_eq!((find.query.text(), find.found), ("", scene.objects.len()));
        assert!(!find.paste(&scene, cut, None), "the clipboard took the cut");
        let paste = |find: &mut Find| match key(find, "ctrl-v") {
            Some(FindKey::Paste(id)) => id,
            key => panic!("Ctrl+V did {key:?}"),
        };
        let id = paste(&mut find);
        assert!(find.paste(&scene, id, Some("deploy\nchecklist".into())));
        assert_eq!(find.query.text(), "deploy");
        assert_eq!(titles(&find, &scene)[0], "Deploy checklist");
        assert_eq!(key(&mut find, "shift-home"), Some(FindKey::Changed));
        let id = paste(&mut find);
        assert!(find.paste(&scene, id, Some("zebra\r\n".into())));
        assert_eq!(
            find.query.text(),
            "zebra",
            "a paste replaces what is selected"
        );
        let id = paste(&mut find);
        assert!(
            !find.paste(&scene, id, Some("\nzebra".into())),
            "an empty first line brings nothing"
        );
        // A paste too long to read whole still brings the start of its first line.
        key(&mut find, "ctrl-a");
        let id = paste(&mut find);
        let huge = Pasted::new(format!("deploy\n{}", "x".repeat(NOTE_BYTES)));
        assert!(find.paste(&scene, id, Some(huge.into_text())));
        assert_eq!(find.query.text(), "deploy");
    }

    /// `A|B`, Ctrl+V while the clipboard's owner is slow, then `!`: the paste lands where it was
    /// asked for, `AX!B`. A Cut whose text the clipboard does not take comes back where it was cut
    /// from, as though it had been refused at once: Right, then `?`, goes after it; and typing
    /// what is selected goes past it.
    #[test]
    fn a_late_paste_lands_where_it_was_asked_for_and_a_refused_cut_comes_back() {
        let scene = fixture();
        let mut find = Find::new(&scene);
        let key = |find: &mut Find, chord: &'static str| {
            find.key(&scene, &Keystroke::parse(chord).unwrap())
        };
        typed(&mut find, &scene, "AB");
        key(&mut find, "left");
        let Some(FindKey::Paste(paste)) = key(&mut find, "ctrl-v") else {
            panic!("Ctrl+V pastes");
        };
        assert!(find.type_text(&scene, None, "!"));
        assert!(find.paste(&scene, paste, Some("X".into())));
        assert_eq!(find.query.text(), "AX!B");
        key(&mut find, "shift-left");
        key(&mut find, "shift-left");
        let Some(FindKey::Cut(text, cut)) = key(&mut find, "ctrl-x") else {
            panic!("Ctrl+X cuts");
        };
        assert_eq!((text.as_str(), find.query.text()), ("X!", "AB"));
        key(&mut find, "right");
        assert!(find.type_text(&scene, None, "?"));
        assert_eq!(find.query.text(), "AB?");
        assert!(
            find.paste(&scene, cut, Some(text)),
            "the clipboard did not take it"
        );
        assert_eq!(find.query.text(), "AX!?B");
        key(&mut find, "shift-left");
        assert!(find.type_text(&scene, None, "?") && find.type_text(&scene, None, "."));
        assert_eq!(find.query.text(), "AX!?.B");
        // A Cut's text comes back whole, longer than a paste brings; Cuts made from right to
        // left come back in the order of the text, whichever the clipboard refuses first.
        typed(&mut find, &scene, &"q".repeat(1400));
        key(&mut find, "ctrl-a");
        let Some(FindKey::Cut(text, cut)) = key(&mut find, "ctrl-x") else {
            panic!("Ctrl+X cuts");
        };
        assert!(find.paste(&scene, cut, Some(text)));
        assert_eq!(find.query.len(), 1400);
        for refused in [[0, 1], [1, 0]] {
            typed(&mut find, &scene, "abc");
            let cuts: Vec<_> = (0..2)
                .map(|_| {
                    key(&mut find, "shift-left");
                    match key(&mut find, "ctrl-x") {
                        Some(FindKey::Cut(text, cut)) => (text, cut),
                        key => panic!("Ctrl+X did {key:?}"),
                    }
                })
                .collect();
            for index in refused {
                let (text, cut) = cuts[index].clone();
                find.paste(&scene, cut, Some(text));
            }
            assert_eq!(find.query.text(), "abc", "{refused:?}");
        }
    }

    #[test]
    fn find_types_what_the_platform_commits_for_altgr_and_a_dead_key() {
        let scene = fixture();
        for keys in crate::answering::altgr_and_dead_keys() {
            let mut find = Find::new(&scene);
            for (event, commits) in keys {
                let key = find.key(&scene, &crate::answering::typed_key(&event));
                // Only a key that Find takes goes no further.
                if matches!(key, None | Some(FindKey::Input))
                    && let Some(text) = commits
                {
                    assert!(find.type_text(&scene, None, text));
                }
            }
            assert_eq!(find.query.text(), "@€ñ");
        }
    }

    #[test]
    fn ranks_title_prefix_then_word_then_title_then_the_rest_each_in_reading_order() {
        let scene = fixture();
        let mut find = Find::new(&scene);
        // No query lists every object, in reading order.
        assert_eq!(find.found, scene.objects.len());
        assert_eq!(
            titles(&find, &scene)[..3],
            ["Release train", "Deploy checklist", "Redeploy notes"]
        );
        typed(&mut find, &scene, "  DEPLOY ");
        assert_eq!(
            titles(&find, &scene),
            ["Deploy checklist", "Notes for deploy day", "Redeploy notes"]
        );
        // Every word must match, in the title or in the rest.
        typed(&mut find, &scene, "notes deploy");
        assert_eq!(
            titles(&find, &scene),
            ["Redeploy notes", "Notes for deploy day"]
        );
        typed(&mut find, &scene, "deploy ship");
        assert_eq!(titles(&find, &scene), ["Deploy checklist"]);
        typed(&mut find, &scene, "deploy zebra");
        assert!(find.matches.is_empty() && find.current(&scene).is_none());
    }

    #[test]
    fn matches_kind_id_group_agent_asker_body_and_shape_text() {
        let scene = fixture();
        let mut find = Find::new(&scene);
        for (query, id) in [
            ("terminal", "obj_build"),
            ("obj_redeploy", "obj_redeploy"),
            ("opus-ink", "obj_build"),
            ("planner", "obj_ask"),
            ("the train?", "obj_ask"),
            ("tag the release", "obj_check"),
            ("zebra", "obj_box"),
        ] {
            typed(&mut find, &scene, query);
            assert_eq!(find.current(&scene).unwrap().id, id, "{query}");
        }
        // A member matches by its group's title, and its row names the group.
        typed(&mut find, &scene, "release train");
        let ids: Vec<_> = find
            .matches
            .iter()
            .map(|found| scene.objects[found.index].id.as_str())
            .collect();
        assert_eq!(ids, ["obj_train", "obj_check", "obj_build"]);
        let train = scene
            .objects
            .iter()
            .position(|object| object.id == "obj_train")
            .unwrap();
        assert_eq!(
            find.member_of(&find.entries[find.matches[1].index]),
            [train as u32]
        );
        // The row shows the body line that matches.
        typed(&mut find, &scene, "ship");
        let check = find
            .matches
            .iter()
            .find(|found| scene.objects[found.index].id == "obj_check")
            .unwrap();
        assert_eq!(
            &*scene.objects[check.index].body().unwrap().lines[check.line.unwrap()],
            "- ship it"
        );
    }

    #[test]
    fn moves_within_matches_and_keeps_its_object_across_a_new_snapshot() {
        let scene = fixture();
        let mut find = Find::new(&scene);
        typed(&mut find, &scene, "deploy");
        find.step(true);
        assert_eq!(find.current(&scene).unwrap().id, "obj_redeploy");
        find.step(false);
        find.step(false);
        assert_eq!(find.current(&scene).unwrap().id, "obj_later");
        // The checklist leaves, and another note moves ahead of the cursor's.
        let next = board(
            "brd_find",
            vec![
                object(
                    "obj_first",
                    "note",
                    [0., -400.],
                    json!({"title": "Deploy first"}),
                ),
                object(
                    "obj_later",
                    "note",
                    [0., 600.],
                    json!({"title": "Notes for deploy day"}),
                ),
                object(
                    "obj_redeploy",
                    "note",
                    [800., 0.],
                    json!({"title": "Redeploy notes"}),
                ),
            ],
        );
        let kept = find.current(&scene).map(|object| object.id.clone());
        find.reindex(&next, kept.as_deref());
        assert_eq!(find.current(&next).unwrap().id, "obj_later");
        assert_eq!(
            titles(&find, &next),
            ["Deploy first", "Notes for deploy day", "Redeploy notes"]
        );
        // An object that no longer matches leaves the cursor at the top.
        find.reindex(&next, Some("obj_check"));
        assert_eq!(find.cursor, 0);
    }

    #[test]
    fn lists_at_most_its_rows_of_a_large_board_and_counts_the_rest() {
        let objects = (0..600)
            .map(|n| {
                object(&format!("obj_{n:03}"), "note", [(n % 30) as f64 * 400., (n / 30) as f64 * 300.], json!({
                    "title": format!("tile {n}"),
                    "markdown": (0..24).map(|line| format!("line {line} of tile {n} with words")).collect::<Vec<_>>().join("\n"),
                }))
            })
            .collect();
        let scene = board("brd_large", objects);
        let mut find = Find::new(&scene);
        assert_eq!((find.found, find.matches.len()), (600, ROWS));
        typed(&mut find, &scene, "tile 59");
        // "tile 59" and "tile 590" to "tile 599" start with it, and "tile 159" to "tile 559" hold
        // both its words.
        assert_eq!(find.found, 16);
        assert_eq!(find.current(&scene).unwrap().id, "obj_059");
        typed(&mut find, &scene, "words");
        assert_eq!((find.found, find.matches.len()), (600, ROWS));
        assert_eq!(
            find.matches
                .iter()
                .map(|found| found.line)
                .collect::<Vec<_>>(),
            vec![Some(0); ROWS]
        );
    }

    #[test]
    fn a_shape_or_arrow_without_text_matches_by_its_kind() {
        let scene = board(
            "brd_kinds",
            vec![
                object("obj_rect", "shape", [0., 0.], json!({"kind": "rect"})),
                json!({
                    "id": "obj_link", "type": "arrow", "rev": 1, "z": 2,
                    "frame": {"x": 0, "y": 300, "w": 100, "h": 1},
                    "props": {"from": {"point": [0, 300]}, "to": {"point": [100, 300]}, "label": "Feeds"},
                }),
            ],
        );
        let mut find = Find::new(&scene);
        typed(&mut find, &scene, "shape");
        assert_eq!(find.current(&scene).unwrap().id, "obj_rect");
        typed(&mut find, &scene, "feeds");
        assert_eq!(find.current(&scene).unwrap().id, "obj_link");
        assert_eq!(find.found, 1);
    }

    #[test]
    fn a_question_matches_by_its_text_under_its_kind_for_a_title() {
        let scene = fixture();
        let entry = &Find::new(&scene).entries[scene
            .objects
            .iter()
            .position(|o| o.kind == Kind::Question)
            .unwrap()];
        assert_eq!(entry.title, "question");
        assert_eq!(rank(entry, "train", |_| false), Some(3));
    }

    #[test]
    fn matches_a_member_by_the_title_of_each_group_it_is_in() {
        // As the review found it: Amberlane and Cobaltlane both list Mooring, which Find matched
        // only by the first group that listed it.
        let group = |id: &str, title: &str, x: f64| {
            object(
                id,
                "group",
                [x, 0.],
                json!({"title": title, "members": ["obj_mooring"]}),
            )
        };
        let scene = board(
            "brd_lanes",
            vec![
                group("obj_amber", "Amberlane", 0.),
                group("obj_cobalt", "Cobaltlane", 400.),
                object(
                    "obj_mooring",
                    "note",
                    [0., 300.],
                    json!({"title": "Mooring"}),
                ),
            ],
        );
        let mut find = Find::new(&scene);
        for query in [
            "amberlane mooring",
            "COBALTLANE mooring",
            "cobaltlane amberlane",
        ] {
            typed(&mut find, &scene, query);
            assert_eq!(
                (find.found, find.current(&scene).unwrap().id.as_str()),
                (1, "obj_mooring"),
                "{query}"
            );
        }
        // Each group's title is held once, in its own entry: the member holds only their indices.
        let mooring = &find.entries[find.matches[0].index];
        assert_eq!(mooring.title, "mooring");
        assert!(!mooring.text.contains("lane"));
        assert_eq!(find.groups.len(), 2);
        assert_eq!(
            find.detail(&scene, &find.matches[0]),
            "note   ·   Amberlane   ·   Cobaltlane"
        );
        typed(&mut find, &scene, "amberlane cobaltlane zebra");
        assert_eq!(find.found, 0);
    }

    #[test]
    fn a_rows_line_under_its_title_stops_past_what_the_row_shows() {
        // A member of 40 groups, each with a title of 300 characters.
        let groups = (0..40).map(|n| {
            object(
                &format!("obj_g{n:02}"),
                "group",
                [n as f64 * 400., 0.],
                json!({"title": format!("{n:02}{}", "g".repeat(298)), "members": ["obj_crew"]}),
            )
        });
        let crew = object("obj_crew", "note", [0., 300.], json!({"title": "Crew"}));
        let scene = board("brd_crew", groups.chain([crew]).collect());
        let mut find = Find::new(&scene);
        typed(&mut find, &scene, "crew");
        assert_eq!(
            find.member_of(&find.entries[find.matches[0].index]).len(),
            40
        );
        let detail = find.detail(&scene, &find.matches[0]);
        assert!(detail.starts_with("note   ·   00ggg"));
        assert!(
            detail.len() < DETAIL_BYTES + "   ·   ".len() + 200,
            "{}",
            detail.len()
        );
    }

    #[test]
    fn matches_a_closed_ask_by_who_asked_it() {
        // A cancelled ask still names who asked it, as its props have it.
        let scene = board(
            "brd_closed",
            vec![object(
                "obj_ticket",
                "question",
                [0., 0.],
                json!({
                    "question": "Review the timetable?", "status": "cancelled",
                    "asker": {"name": "Astra"}, "options": [{"id": "saffron", "label": "Saffron"}],
                }),
            )],
        );
        assert!(scene.asks.is_empty());
        let mut find = Find::new(&scene);
        typed(&mut find, &scene, "astra");
        assert_eq!(find.current(&scene).unwrap().id, "obj_ticket");
    }

    #[test]
    fn holds_a_groups_title_once_and_matches_its_members_by_it() {
        // As the review found it: a group of 599 members whose title is 128 KiB, which Find copied
        // into each member's entry, 75 MiB in all.
        let title = format!("{} convoy", "W".repeat(128 * 1024));
        let members: Vec<String> = (0..599).map(|n| format!("obj_m{n:03}")).collect();
        let group = json!({
            "id": "obj_group", "type": "group", "rev": 1, "z": 0,
            "frame": {"x": -40, "y": -40, "w": 12_400, "h": 6_400},
            "props": {"title": title, "members": members},
        });
        let scene = board(
            "brd_crowd",
            [group]
                .into_iter()
                .chain(members.iter().enumerate().map(|(n, id)| {
                    let at = [(n % 30) as f64 * 400., (n / 30) as f64 * 300.];
                    object(id, "note", at, json!({"title": format!("member {n}")}))
                }))
                .collect(),
        );
        let mut find = Find::new(&scene);
        let held: usize = find
            .entries
            .iter()
            .map(|entry| entry.title.len() + entry.text.len())
            .sum();
        assert!(held < title.len() + 32 * 1024, "{held} bytes");
        // One index for each member's group, and no copy of its title.
        assert_eq!(find.groups, vec![0; 599]);
        assert!(
            find.detail(
                &scene,
                &Found {
                    index: 1,
                    line: None
                }
            )
            .len()
                < DETAIL_BYTES
        );
        // Its last word names the group first, then each member, in reading order.
        typed(&mut find, &scene, "convoy");
        assert_eq!(find.found, 600);
        let ids: Vec<_> = find.matches[..3]
            .iter()
            .map(|found| scene.objects[found.index].id.as_str())
            .collect();
        assert_eq!(ids, ["obj_group", "obj_m000", "obj_m001"]);
        // With words of a member's own, only the members that hold them.
        typed(&mut find, &scene, "CONVOY member 59");
        assert_eq!(find.current(&scene).unwrap().id, "obj_m059");
        // 59, 159 to 559, and 590 to 598.
        assert_eq!(find.found, 15);
        typed(&mut find, &scene, "convoy zebra");
        assert_eq!(find.found, 0);
    }

    #[test]
    fn holds_a_terminals_name_and_model_once_for_every_ask_it_makes() {
        // As the review found it: 599 cancelled asks that name a terminal whose name is 128 KiB,
        // which Find copied into each ask's entry, 78 MiB in all.
        let name = format!("{} Voyager", "W".repeat(128 * 1024));
        let terminal = object(
            "obj_voyager",
            "terminal",
            [0., 0.],
            json!({"name": name, "agent": {"model": "Opus-Ink"}}),
        );
        // And two open asks, which hold a copy of its name and model each.
        let asks = (0..601).map(|n| {
            let status = if n < 599 { "cancelled" } else { "open" };
            let at = [(n % 30) as f64 * 400., 300. + (n / 30) as f64 * 300.];
            object(
                &format!("obj_a{n:03}"),
                "question",
                at,
                json!({
                    "question": format!("Ask {n}?"), "status": status,
                    "asker": {"tile": "obj_voyager"},
                }),
            )
        });
        let scene = board("brd_voyager", [terminal].into_iter().chain(asks).collect());
        assert_eq!(scene.asks.len(), 2);
        let mut find = Find::new(&scene);
        assert_eq!(find.askers, [fold(&name), "opus-ink".into()]);
        let held: usize = find
            .entries
            .iter()
            .map(|entry| entry.title.len() + entry.text.len())
            .sum();
        // The terminal's own entry holds its name once more.
        assert!(held < name.len() + 64 * 1024, "{held} bytes");
        let asked: Vec<_> = (find.entries.iter().zip(&scene.objects))
            .filter(|(_, object)| object.kind == Kind::Question)
            .map(|(entry, _)| entry.asked)
            .collect();
        assert_eq!(asked, vec![[Some(0), Some(1)]; 601]);
        // The terminal first, by a word of its name, then each ask, in reading order.
        typed(&mut find, &scene, "voyager");
        assert_eq!(find.found, 602);
        let ids: Vec<_> = find.matches[..3]
            .iter()
            .map(|found| scene.objects[found.index].id.as_str())
            .collect();
        assert_eq!(ids, ["obj_voyager", "obj_a000", "obj_a001"]);
        typed(&mut find, &scene, "OPUS-INK voyager ask 598?");
        assert_eq!(find.current(&scene).unwrap().id, "obj_a598");
        assert_eq!(find.found, 1);
        typed(&mut find, &scene, "voyager ask 600?");
        assert_eq!(find.current(&scene).unwrap().id, "obj_a600");
        typed(&mut find, &scene, "voyager zebra");
        assert_eq!(find.found, 0);
    }

    #[test]
    fn pages_down_and_up_as_far_as_the_first_and_last_matches() {
        let notes = (0..60)
            .map(|n| {
                let at = [(n % 10) as f64 * 400., (n / 10) as f64 * 300.];
                object(
                    &format!("obj_{n:02}"),
                    "note",
                    at,
                    json!({"title": format!("note {n}")}),
                )
            })
            .collect();
        let scene = board("brd_pages", notes);
        let mut find = Find::new(&scene);
        let at = |find: &Find| find.current(&scene).unwrap().id.clone();
        find.page(false);
        assert_eq!((find.cursor, at(&find)), (PAGE, format!("obj_{PAGE:02}")));
        find.page(false);
        find.page(true);
        assert_eq!(find.cursor, PAGE);
        for _ in 0..ROWS {
            find.page(false);
        }
        assert_eq!(
            (find.cursor, at(&find)),
            (ROWS - 1, format!("obj_{:02}", ROWS - 1))
        );
        find.page(true);
        assert_eq!(find.cursor, ROWS - 1 - PAGE);
        for _ in 0..ROWS {
            find.page(true);
        }
        assert_eq!(find.cursor, 0);
        typed(&mut find, &scene, "zebra");
        find.page(false);
        assert_eq!(find.cursor, 0);
    }

    #[test]
    fn folds_each_character_alone_as_unicode_case_folding_does() {
        // In order, for the binary search.
        assert!(FOLDS.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for text in ["ΟΣ", "Ος", "ος", "οσ"] {
            assert_eq!(fold(text), "οσ", "{text}");
        }
        for text in ["Straße", "STRAẞE", "STRASSE", "strasse"] {
            assert_eq!(fold(text), "strasse", "{text}");
        }
        for (text, folded) in [
            ("µ", "μ"),
            ("Μ", "μ"),
            ("ſ", "s"),
            ("İ", "i\u{307}"),
            ("ŉ", "\u{2bc}n"),
            ("ﬁ", "fi"),
            ("ᾼ", "αι"),
            ("ΐ", "ι\u{308}\u{301}"),
        ] {
            assert_eq!(fold(text), folded, "{text}");
            assert_eq!(fold(folded), folded, "{text}");
        }
        // Cherokee folds to capitals: its lowercase tells the same characters apart.
        assert_eq!(fold("Ꭰ"), fold("ꭰ"));
    }

    #[test]
    fn matches_a_terminal_and_its_asks_however_its_name_and_model_are_cased() {
        // As the review found it: `ΟΣ` lowered to `ος`, which `ΟΣΑ`, lowered to `οσα`, does not
        // hold, and `STRASSE` did not match `Straße`.
        let ask = |id: &str, status: &str, x: f64| {
            object(
                id,
                "question",
                [x, 300.],
                json!({"question": "Ship it?", "status": status, "asker": {"tile": "obj_osa"}}),
            )
        };
        let scene = board(
            "brd_osa",
            vec![
                object(
                    "obj_osa",
                    "terminal",
                    [0., 0.],
                    json!({"name": "ΟΣΑ", "agent": {"model": "Straße"}}),
                ),
                ask("obj_open", "open", 0.),
                ask("obj_cancelled", "cancelled", 400.),
            ],
        );
        assert_eq!(scene.asks.len(), 1);
        let mut find = Find::new(&scene);
        assert_eq!(find.askers, ["οσα", "strasse"]);
        for query in [
            "Ο", "ΟΣ", "ΟΣΑ", "ος", "οσ", "straße", "STRASSE", "strasse", "STRAẞE",
        ] {
            typed(&mut find, &scene, query);
            assert_eq!(
                (find.found, find.current(&scene).unwrap().id.as_str()),
                (3, "obj_osa"),
                "{query}"
            );
        }
        typed(&mut find, &scene, "ΟΣΣ");
        assert_eq!(find.found, 0);
    }

    #[test]
    fn ranks_and_shows_the_line_that_matches_where_folding_changes_its_length() {
        // `ΐ` folds to three characters and `ẞ` to two, so the title's folded offsets are not its
        // own: `ΟΣ` starts a word 9 bytes into the folded title, inside the `Σ` of the title.
        let scene = board(
            "brd_lines",
            vec![object(
                "obj_route",
                "note",
                [0., 0.],
                json!({"title": "ΐẞ ΟΣΑ", "markdown": "first line\nΐ then Straße\nΟΣΑ last"}),
            )],
        );
        let mut find = Find::new(&scene);
        for (query, best, line, shown) in [
            ("STRASSE", 3, 1, "ΐ then Straße"),
            ("ΟΣ", 1, 2, "ΟΣΑ last"),
            ("ΐ ΟΣ", 2, 1, "ΐ then Straße"),
            ("ΐss", 0, 0, "first line"),
        ] {
            assert_eq!(
                rank(&find.entries[0], &fold(query), |_| false),
                Some(best),
                "{query}"
            );
            typed(&mut find, &scene, query);
            assert_eq!(find.matches[0].line, Some(line), "{query}");
            assert_eq!(
                find.detail(&scene, &find.matches[0]),
                format!("note   ·   {shown}"),
                "{query}"
            );
        }
    }

    #[test]
    fn a_word_starts_past_no_letter_or_digit_however_many_marks_follow_it() {
        // In order, for the binary search: each range's first character, then the one past its last.
        assert!(MARKS.len().is_multiple_of(2) && MARKS.windows(2).all(|pair| pair[0] < pair[1]));
        // Nonspacing, spacing and enclosing marks: the first and last of all, and one each of
        // Unicode 17 and 18.
        for c in [
            '\u{300}',
            '\u{301}',
            '\u{308}',
            '\u{345}',
            '\u{903}',
            '\u{20dd}',
            '\u{1ad0}',
            '\u{1ade}',
            '\u{e01ef}',
        ] {
            assert!(is_mark(c), "{c:?}");
        }
        for c in [
            'a',
            '1',
            ' ',
            'ι',
            '\u{2ff}',
            '\u{370}',
            '\u{e01f0}',
            char::MAX,
        ] {
            assert!(!is_mark(c), "{c:?}");
        }
        // As the review found it: `ΐ` folds to `ι` and two marks, which the `ου` after them took
        // for the end of a word, so `1 Μαΐου` came before `Ο ουρανός`, a word of which `ου` starts.
        let note =
            |id: &str, y: f64, title: &str| object(id, "note", [0., y], json!({"title": title}));
        let scene = board(
            "brd_marks",
            vec![
                note("obj_may", 0., "1 Μαΐου"),
                note("obj_sky", 300., "Ο ουρανός"),
                note("obj_acute", 600., "a\u{301}bc"),
                note("obj_word", 900., "x bc"),
                note("obj_spaced", 1200., "x \u{301}bc"),
            ],
        );
        let mut find = Find::new(&scene);
        // The rank of each object that matches, by its ID.
        let ranks = |find: &Find, query: &str| {
            let query = fold(query);
            let mut ranks: Vec<(&str, u8)> = scene
                .objects
                .iter()
                .zip(&find.entries)
                .filter_map(|(object, entry)| {
                    Some((object.id.as_str(), rank(entry, &query, |_| false)?))
                })
                .collect();
            ranks.sort();
            ranks
        };
        assert_eq!(ranks(&find, "ου"), [("obj_may", 2), ("obj_sky", 1)]);
        typed(&mut find, &scene, "ΟΥ");
        assert_eq!(titles(&find, &scene), ["Ο ουρανός", "1 Μαΐου"]);
        // A mark after a letter starts no word, and one after a space does.
        assert_eq!(
            ranks(&find, "bc"),
            [("obj_acute", 2), ("obj_spaced", 1), ("obj_word", 1)]
        );
        typed(&mut find, &scene, "BC");
        assert_eq!(titles(&find, &scene), ["x bc", "x \u{301}bc", "a\u{301}bc"]);
    }

    #[test]
    fn a_word_starts_at_any_match_however_matches_overlap_or_marks_pile_up() {
        // As the review found it: past the `go go` inside `mango`, the one that starts a word
        // overlaps it, and `2 mango go go` comes before `1 tango go`, above it.
        let note =
            |id: &str, y: f64, title: &str| object(id, "note", [0., y], json!({"title": title}));
        let scene = board(
            "brd_overlap",
            vec![
                note("obj_tango", 0., "1 tango go"),
                note("obj_mango", 300., "2 mango go go"),
            ],
        );
        let mut find = Find::new(&scene);
        typed(&mut find, &scene, "go go");
        assert_eq!(titles(&find, &scene), ["2 mango go go", "1 tango go"]);
        // Each reads its text once, where reading back from each match for a letter or digit, or
        // looking for a match from each place in turn, would read it over and over: marks after a
        // letter, each one a match; a match every two bytes, each after a letter; and dashes, from
        // each of which a match would run on but for the `x` that ends the query.
        let marks = "\u{301}".repeat(1 << 16);
        let pairs = "a-".repeat(1 << 16);
        let paired = format!("-{}", "a-".repeat(1 << 15));
        let dashes = "-".repeat(1 << 17);
        let dashed = format!("{}x", "-".repeat(1 << 16));
        for (case, (text, query, starts)) in [
            (format!("a{marks}"), "\u{301}", false),
            (format!("a{marks} \u{301}"), "\u{301}", true),
            (pairs.clone(), paired.as_str(), false),
            (format!("{pairs} {paired}"), paired.as_str(), true),
            (dashes.clone(), dashed.as_str(), false),
            (format!("{dashes}x"), dashed.as_str(), true),
            ("2 mango go go".into(), "go go", true),
            ("1 tango go".into(), "go go", false),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(starts_word(&text, query), starts, "case {case}");
        }
    }

    /// Nothing committed over no range, as Windows' Japanese input method commits when it cancels
    /// a composition, deletes nothing: the query and what it selects stay. Nothing over a range
    /// that the platform names deletes it.
    #[test]
    fn nothing_committed_over_no_range_deletes_nothing() {
        let scene = fixture();
        let mut find = Find::new(&scene);
        assert!(find.type_text(&scene, None, "deploy"));
        for _ in 0..2 {
            find.key(&scene, &Keystroke::parse("shift-left").unwrap());
        }
        assert!(!find.type_text(&scene, None, ""));
        assert_eq!(
            (find.query.text(), find.query.selection()),
            ("deploy", 4..6)
        );
        assert!(find.type_text(&scene, Some(4..6), ""));
        assert_eq!(find.query.text(), "depl");
    }

    /// As the review found it: `zebra` found, Ctrl+A and a paste of `Redeploy` that waits, then
    /// Enter, which chose the zebra crossing before the paste matched anew. Enter waits for what
    /// lands in the query, then chooses from what matches it, the note it names; it waits for a
    /// paste that brings nothing too, and for a Cut's text, and another key takes it back.
    #[test]
    fn enter_waits_for_a_paste_into_the_query_and_chooses_from_what_it_then_matches() {
        let scene = fixture();
        let mut find = Find::new(&scene);
        let key = |find: &mut Find, chord: &'static str| {
            find.key(&scene, &Keystroke::parse(chord).unwrap())
        };
        let paste = |find: &mut Find| match key(find, "ctrl-v") {
            Some(FindKey::Paste(paste)) => paste,
            key => panic!("Ctrl+V did {key:?}"),
        };
        let current = |find: &Find| find.current(&scene).map(|object| object.id.clone());
        typed(&mut find, &scene, "zebra");
        key(&mut find, "ctrl-a");
        let redeploy = paste(&mut find);
        assert_eq!(key(&mut find, "enter"), Some(FindKey::Choose));
        let enter = Keystroke::parse("enter").unwrap();
        let mut keys = crate::answering::Answering::default();
        assert!(!keys.held(&enter, false));
        assert_eq!(
            find.choose(|| Viewer::latch_keys(
                &mut keys,
                #[cfg(target_os = "linux")]
                &mut None,
            )),
            None,
            "Enter waits for the paste"
        );
        assert_eq!(
            find.query.text(),
            "",
            "what the paste replaces goes at once"
        );
        assert_eq!(find.chosen(), None);
        assert!(find.paste(&scene, redeploy, Some("Redeploy".into())));
        assert_eq!(find.chosen(), Some(0));
        assert_eq!(current(&find).as_deref(), Some("obj_redeploy"));
        assert_eq!(find.chosen(), None, "it chooses once");
        assert!(
            keys.latched(&enter),
            "the held Return cannot reach the drawer"
        );
        keys.key_up(&enter);
        assert!(!keys.latched(&enter), "a fresh Return reaches the drawer");

        // Another key takes Enter back.
        key(&mut find, "ctrl-a");
        let zebra = paste(&mut find);
        key(&mut find, "enter");
        assert_eq!(find.choose(|| {}), None);
        key(&mut find, "down");
        assert!(find.paste(&scene, zebra, Some("zebra".into())));
        assert_eq!(find.chosen(), None, "Down took Enter back");
        // A paste that brings nothing: Enter chooses from the query as it is, once it hears so.
        let nothing = paste(&mut find);
        key(&mut find, "enter");
        assert_eq!(find.choose(|| {}), None);
        assert!(!find.paste(&scene, nothing, None));
        assert_eq!(find.chosen(), Some(0));
        // A Cut's text, which may come back, as Find hears once the clipboard takes it or not.
        key(&mut find, "ctrl-a");
        let Some(FindKey::Cut(_, cut)) = key(&mut find, "ctrl-x") else {
            panic!("Ctrl+X cuts");
        };
        key(&mut find, "enter");
        assert_eq!(find.choose(|| {}), None);
        assert!(find.paste(&scene, cut, Some("zebra".into())));
        assert_eq!(find.chosen(), Some(0));
        assert_eq!(current(&find).as_deref(), Some("obj_box"));
        // With nothing waiting, Enter chooses at once.
        assert_eq!(
            find.choose(|| panic!("immediate Enter must not defer")),
            Some(0)
        );
    }

    /// As the review found it, with a paste between: `zeb` found, Ctrl+V at its end, whose answer
    /// is slow, then Ctrl+A and Ctrl+V over all of it, answered with `Redeploy`. The second
    /// replaced all that the first could bring, so the first waits no more, though it is never
    /// answered: Enter chooses what `Redeploy` names at once, and the first's late answer lands
    /// nowhere.
    #[test]
    fn a_paste_that_a_later_paste_replaced_waits_no_more() {
        let scene = fixture();
        let mut find = Find::new(&scene);
        typed(&mut find, &scene, "zeb");
        let key = |find: &mut Find, chord: &'static str| {
            find.key(&scene, &Keystroke::parse(chord).unwrap())
        };
        let Some(FindKey::Paste(stalled)) = key(&mut find, "ctrl-v") else {
            panic!("Ctrl+V did not request a paste");
        };
        key(&mut find, "ctrl-a");
        let Some(FindKey::Paste(paste)) = key(&mut find, "ctrl-v") else {
            panic!("Ctrl+V did not request a paste");
        };
        assert!(find.paste(&scene, paste, Some("Redeploy".into())));
        assert_eq!(find.query.text(), "Redeploy");
        assert_eq!(find.choose(|| panic!("Enter waits for nothing")), Some(0));
        assert_eq!(
            find.current(&scene).map(|object| object.id.as_str()),
            Some("obj_redeploy")
        );
        assert!(!find.paste(&scene, stalled, Some("late".into())));
        assert_eq!(find.query.text(), "Redeploy");
    }

    /// As the review found it (r10): Find let go of what an input method composed, so a commit
    /// that names part of it, as Windows' and macOS' input methods name what they convert, went
    /// over the query's own text; and a commit of nothing over no range, as an input method's
    /// cancelling, took back an Enter that waited for a paste. The query keeps what is composed
    /// until it commits, all of it, and only what types takes back the Enter.
    #[test]
    fn the_query_keeps_what_is_composed_and_only_typing_takes_back_a_waiting_enter() {
        let scene = fixture();
        let mut find = Find::new(&scene);
        typed(&mut find, &scene, "ab");
        assert!(find.compose(None, "かな", None));
        assert_eq!(find.composition.visible(&find.query), "abかな");
        assert_eq!(find.composition.range(&find.query), Some(2..4));
        assert!(find.type_text(&scene, Some(3..4), "奈"));
        assert_eq!(find.query.text(), "abか奈");
        assert!(find.composition.is_empty());

        find.key(&scene, &Keystroke::parse("ctrl-a").unwrap());
        let Some(FindKey::Paste(paste)) = find.key(&scene, &Keystroke::parse("ctrl-v").unwrap())
        else {
            panic!("Ctrl+V pastes");
        };
        assert_eq!(find.choose(|| {}), None, "Enter waits for the paste");
        assert!(!find.type_text(&scene, None, ""), "a cancel types nothing");
        assert!(!find.compose(None, "", None), "nor does composing nothing");
        assert!(find.paste(&scene, paste, Some("Redeploy".into())));
        assert_eq!(find.chosen(), Some(0), "and Enter still waited");
        assert_eq!(
            find.current(&scene).map(|object| object.id.as_str()),
            Some("obj_redeploy")
        );
    }

    /// As a review of r11 found it: `語語語`, a paste of `語` asked for at its start, then Home,
    /// Right, Right, Shift+End and Delete, which show `語語`, and an input method that composes
    /// `好` over the first of them, a range it names. The paste lands `語` before what is composed
    /// over, which then shows second, `語好`, though the query and its caret are as they were:
    /// what shows changed, which Find says so that it is drawn again, without filtering anew.
    #[test]
    fn a_paste_that_moves_only_what_is_composed_says_what_shows_changed() {
        let scene = fixture();
        let mut find = Find::new(&scene);
        typed(&mut find, &scene, "語語語");
        let key = |find: &mut Find, chord: &'static str| {
            find.key(&scene, &Keystroke::parse(chord).unwrap())
        };
        key(&mut find, "home");
        let Some(FindKey::Paste(paste)) = key(&mut find, "ctrl-v") else {
            panic!("Ctrl+V pastes");
        };
        for chord in ["home", "right", "right", "shift-end", "delete"] {
            key(&mut find, chord);
        }
        assert_eq!(find.query.text(), "語語");
        assert!(find.compose(Some(0..1), "好", None));
        assert_eq!(find.composition.visible(&find.query), "好語");
        let caret = find.query.caret();
        assert!(find.paste(&scene, paste, Some("語".into())));
        assert_eq!(
            (find.query.text(), find.query.caret()),
            ("語語", caret),
            "the query and its caret are as they were"
        );
        assert_eq!(find.composition.visible(&find.query), "語好");
    }
}
