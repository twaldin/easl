//! The work panel, docked beside the board: what waits on the user and the agents, over all open
//! boards, and the sections that the shown board's host adds ([`easl_desktop::follow_work`]).

use super::app_menu::Asked;
use super::attention::{Item, Landing, Reason};
use super::board_tabs::BoardKey;
use super::drawing_toolbar::Tip;
use super::icons::{self, Icon};
use super::menu::{Anchor, Menu, Rows};
use super::style::{control, icon_button};
use super::{
    Availability, ChromeTextSize, Viewer, ask_index, content_links::{resolved, web}, image_tiles, nav_history, pixels,
    short_line, xy,
};
use crate::answering::{Phase, Place};
use crate::clipboard;
use crate::palette::{
    ACCENT, ASK, DONE, ERROR, FLOATING, FOCUS_RING, HAIRLINE, HIGHLIGHT, INK, MARKED, MUTED, OUTLINE, PANEL, RAISED, STALE, TILE,
    rgb,
};
use crate::settings::{self, Settings, Side, WorkPanel};
use easl_desktop::{
    Ending, Frame, Kind, Link, Scene, WorkAct, WorkFeed, WorkItem, WorkSection, WorkState, WorkUpdate, follow_work, image_original,
};
use gpui::{
    AnyElement, Context, Div, FontWeight, ListAlignment, ListOffset, ListState, MouseButton, MouseDownEvent, RenderImage,
    SharedString, Stateful, Task, Window, canvas, div, list, prelude::*, px,
};
use serde_json::{Value, json};
use smol::channel::{self, Receiver, Sender};
use std::{
    cell::Cell,
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const NEEDS: &str = "needs_you";
const AGENTS: &str = "agents";
const REVIEW: &str = "review";
const MIN_WIDTH: f32 = 280.;
const MAX_WIDTH: f32 = 800.;
/// How long the settings file has to follow a change made in the panel.
const SAVED: Duration = Duration::from_secs(5);
/// How far into the panel its edge can be taken hold of.
const EDGE: f64 = 4.;
const PICTURE_HEIGHT: f32 = 180.;
/// A picture beside its row, before the row is highlighted.
const THUMB: [f32; 2] = [72., 45.];
/// The most pictures kept, by how they show, and the most thumbs read at once.
const PICTURES: usize = 8;
const THUMBS: usize = 64;
const READS: usize = 2;
/// The side of a row's mark, and where its text starts.
const MARK: f32 = 16.;
/// How much further in the rows inside a row start.
const INDENT: f32 = 16.;
/// The most rows that the settings keep as open, or as folded. Rows come and go for ever.
const KEPT: usize = 200;
/// How many rows of a list inside an open row show at first.
const FEW: usize = 5;
/// Ends the key of the rest of a list. No ID of a feed's is taken for it.
const REST: &str = "\u{1f}rest";
/// The longest title that shares its line, inside an open row.
const LONG: usize = 32;
/// The most buttons for a row's own actions.
const ACTIONS: usize = 3;

/// A feed of the host's, and what it last printed.
struct Feed {
    run: Arc<[String]>,
    sections: Vec<WorkSection>,
    error: Option<SharedString>,
    read: Option<i64>,
}

#[derive(Default)]
struct HostWork {
    feeds: Vec<Feed>,
    problem: Option<SharedString>,
    /// The action that each row waits for, and why the last one of a row failed.
    pending: HashMap<SharedString, (u64, SharedString)>,
    refused: HashMap<SharedString, SharedString>,
}

impl HostWork {
    /// The action `ticket` ended. Returns whether a row waited for it.
    fn acted(&mut self, ticket: u64, outcome: Result<(), String>) -> bool {
        let key = self.pending.iter().find(|(_, (known, _))| *known == ticket).map(|(key, _)| key.clone());
        let Some(key) = key else { return false };
        self.pending.remove(&key);
        if let Err(error) = outcome {
            self.refused.insert(key, error.into());
        }
        true
    }
}

struct Running {
    link: Link,
    acts: Sender<WorkAct>,
    /// Closes once every process has ended.
    ended: Receiver<()>,
}

struct Picture {
    link: Link,
    path: SharedString,
    thumb: bool,
    /// None until it is read, and then None if it cannot be shown.
    image: Option<Option<Arc<RenderImage>>>,
    _cancel: Receiver<()>,
}

/// Where a row leads. A board of None is the one shown.
#[derive(Clone, Debug, PartialEq)]
enum Spot {
    Ask(Option<BoardKey>),
    Tile(Option<BoardKey>),
    /// Wherever its item says.
    Feed,
}

struct Row {
    key: SharedString,
    item: Arc<WorkItem>,
    /// The second line, and the time at its right.
    about: SharedString,
    time: SharedString,
    color: u32,
    spot: Spot,
    feed: Option<Arc<[String]>>,
    depth: u8,
    /// Whether it shows what it holds.
    open: bool,
}

struct Head {
    id: SharedString,
    title: SharedString,
    total: usize,
    /// How many of its rows are at work, if others are not.
    working: Option<usize>,
    /// Why its rows are old, and how old they are.
    error: Option<(SharedString, SharedString)>,
    folded: bool,
}

/// The title of a section inside an open row.
struct Part {
    key: SharedString,
    title: SharedString,
    total: usize,
    error: Option<(SharedString, SharedString)>,
    folded: bool,
    depth: u8,
}

enum Line {
    Problem(SharedString),
    Head(Head),
    Row(Row),
    Part(Part),
    /// How many rows its feed did not print.
    More(usize, u8),
    /// The rest of a long list inside an open row, or the way back to its first rows.
    Rest { key: SharedString, count: Option<usize>, depth: u8 },
    Hidden(Vec<(SharedString, SharedString)>),
}

impl Line {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Problem(_), Self::Problem(_)) | (Self::More(..), Self::More(..)) | (Self::Hidden(_), Self::Hidden(_)) => true,
            (Self::Head(a), Self::Head(b)) => a.id == b.id,
            (Self::Part(a), Self::Part(b)) => a.key == b.key,
            (Self::Rest { key: a, .. }, Self::Rest { key: b, .. }) => a == b,
            (Self::Row(a), Self::Row(b)) => a.key == b.key,
            _ => false,
        }
    }

    /// Whether it is a line of an open row.
    fn inside(&self) -> bool {
        matches!(self, Self::Part(_) | Self::Row(Row { depth: 1.., .. }) | Self::More(_, 1..) | Self::Rest { .. })
    }

    /// What the highlight knows it by, if it can be highlighted: a row, or what more rows are behind.
    fn key(&self) -> Option<&SharedString> {
        match self {
            Self::Row(row) => Some(&row.key),
            Self::Head(head) if head.folded => Some(&head.id),
            Self::Part(part) if part.folded => Some(&part.key),
            Self::Rest { key, .. } => Some(key),
            _ => None,
        }
    }
}

/// An open board: what needs the user there, and its agents.
struct Board<'a> {
    /// None if it is the one shown.
    key: Option<&'a BoardKey>,
    title: &'a str,
    items: &'a [Item],
    agents: &'a [Arc<WorkItem>],
}

/// A row before the panel's arrangement.
struct Source {
    item: Arc<WorkItem>,
    spot: Spot,
    color: u32,
    feed: Option<Arc<[String]>>,
    /// The board it is on, if that is not the one shown.
    board: Option<SharedString>,
}

fn color(state: WorkState) -> u32 {
    match state {
        WorkState::NeedsYou => STALE,
        WorkState::Failed => ERROR,
        WorkState::Ready => DONE,
        WorkState::Working => ACCENT,
        // What is over steps back, for what is not to stand out.
        WorkState::Waiting | WorkState::Done | WorkState::Idle => MUTED,
    }
}

/// Whether a failed row carries a longer explanation that needs room for both its title and detail.
fn explains_failure(row: &Row) -> bool {
    row.item.state == WorkState::Failed
        && row.item.detail.as_deref().is_some_and(|detail| !detail.trim().is_empty())
        && (row.item.title.chars().count() > LONG || row.about.chars().count() > LONG)
}

/// Whether a row's mark says its `status` already.
fn shown(state: WorkState, status: &str) -> bool {
    let words: &[&str] = match state {
        WorkState::Working => &["running", "working"],
        WorkState::Waiting => &["waiting"],
        WorkState::Done => &["done"],
        WorkState::Failed => &["failed"],
        WorkState::Idle => &["idle"],
        WorkState::NeedsYou | WorkState::Ready => &[],
    };
    words.iter().any(|word| status.eq_ignore_ascii_case(word))
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64)
}

/// How far `at` is from `now`, by the minutes of the clock, so that all times change at once.
fn age(at: i64, now: i64) -> SharedString {
    let minutes = now.div_euclid(60) - at.div_euclid(60);
    let span = match minutes.abs() {
        0 => return "now".into(),
        minutes @ 1..60 => format!("{minutes}m"),
        minutes if minutes < 24 * 60 => format!("{}h", minutes / 60),
        minutes if minutes < 14 * 24 * 60 => format!("{}d", minutes / (24 * 60)),
        minutes => format!("{}w", minutes / (7 * 24 * 60)),
    };
    if minutes < 0 { format!("in {span}").into() } else { span.into() }
}

/// Whether `title` begins with the name of `project`.
fn names(title: &str, project: &str) -> bool {
    title.strip_prefix(project).is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
}

fn leaves(items: &[Arc<WorkItem>]) -> usize {
    items.iter().map(|item| if item.items.is_empty() { 1 } else { leaves(&item.items) }).sum()
}

/// `item` of a feed. A terminal of an open board says its state itself.
fn told(item: &Arc<WorkItem>, feed: &Feed, agents: &[Source]) -> Source {
    let live = item.object.as_ref().and_then(|object| agents.iter().find(|agent| agent.item.object.as_ref() == Some(object)));
    let (item, spot) = match live {
        Some(live) => (
            Arc::new(WorkItem { state: live.item.state, ..WorkItem::clone(item) }),
            live.spot.clone(),
        ),
        None => (item.clone(), Spot::Feed),
    };
    Source { color: color(item.state), item, spot, feed: Some(feed.run.clone()), board: None }
}

/// Puts a feed's section into the app's own of the same name, and returns how many rows it adds. What
/// both have is one row, which keeps the board's own state. `stale` tells what the board knows to be over.
fn merge(
    rows: &mut Vec<Source>, section: &WorkSection, feed: &Feed, stale: impl Fn(&str) -> bool, told: impl Fn(&Arc<WorkItem>) -> Source,
) -> usize {
    let mut total = section.total;
    for item in &section.items {
        if let Some(object) = &item.object {
            let known = rows.iter_mut().find(|row| row.feed.is_none() && row.item.object.as_ref() == Some(object));
            if let Some(row) = known {
                let board = &row.item;
                let urgent = matches!(board.state, WorkState::NeedsYou | WorkState::Failed);
                let (first, second) = if urgent { (&board.detail, &item.detail) } else { (&item.detail, &board.detail) };
                row.item = Arc::new(WorkItem {
                    id: board.id.clone(),
                    title: board.title.clone(),
                    state: board.state,
                    status: None,
                    detail: first.as_ref().or(second.as_ref()).cloned(),
                    project: item.project.clone().or(board.project.clone()),
                    at: board.at.or(item.at),
                    ..WorkItem::clone(item)
                });
                row.feed = Some(feed.run.clone());
                total = total.saturating_sub(1);
                continue;
            }
            if stale(object) {
                total = total.saturating_sub(1);
                continue;
            }
        }
        rows.push(told(item));
    }
    total
}

struct Built {
    lines: Vec<Line>,
    /// How many things wait on the user.
    needs: usize,
}

/// `answered` tells whether the shown board has a question that no longer waits.
fn build(boards: &[Board<'_>], work: &HostWork, prefs: &WorkPanel, now: i64, answered: impl Fn(&str) -> bool) -> Built {
    let own = |board: &Board<'_>, item: &Arc<WorkItem>, spot: fn(Option<BoardKey>) -> Spot, color| Source {
        item: item.clone(),
        spot: spot(board.key.cloned()),
        color,
        feed: None,
        board: board.key.map(|_| short_line(board.title).into()),
    };
    let mut needs: Vec<_> = boards
        .iter()
        .flat_map(|board| board.items.iter().filter(|item| item.reason != Reason::Done).map(move |item| match item.reason {
            Reason::Ask => own(board, &item.row, Spot::Ask, ASK),
            Reason::Marked => own(board, &item.row, Spot::Tile, MARKED),
            _ => own(board, &item.row, Spot::Tile, STALE),
        }))
        .collect();
    let mut agents: Vec<_> = boards
        .iter()
        .flat_map(|board| board.agents.iter().map(move |agent| {
            // An agent is done until its person has seen what it did.
            own(board, agent, Spot::Tile, if agent.state == WorkState::Done { DONE } else { color(agent.state) })
        }))
        .collect();
    let (mut waiting, mut listed) = (needs.len(), agents.len());

    // A later feed's section takes the place of an earlier one's.
    let mut told_sections: Vec<(&Feed, &WorkSection)> = Vec::new();
    for (feed, section) in work.feeds.iter().flat_map(|feed| feed.sections.iter().map(move |section| (feed, section))) {
        match told_sections.iter_mut().find(|(_, known)| known.id == section.id) {
            Some(known) => *known = (feed, section),
            None => told_sections.push((feed, section)),
        }
    }
    let mut sections: Vec<(Head, Vec<Source>)> = Vec::new();
    let (mut needs_error, mut agents_error) = (None, None);
    let error = |feed: &Feed, section: &WorkSection| {
        let (error, since) = match (&section.error, &feed.error) {
            (Some(error), _) => (error, section.as_of.or(feed.read)),
            (None, Some(error)) => (error, feed.read),
            (None, None) => return None,
        };
        Some((error.clone(), since.map_or_else(SharedString::default, |since| age(since, now))))
    };
    for (feed, section) in told_sections {
        match section.id.as_ref() {
            NEEDS => {
                let working = |object: &str| {
                    agents.iter().any(|agent| agent.item.object.as_deref() == Some(object) && agent.item.state == WorkState::Working)
                };
                waiting += merge(&mut needs, section, feed, |object| answered(object) || working(object), |item| {
                    Source { color: color(item.state), item: item.clone(), ..told(item, feed, &agents) }
                });
                needs_error = error(feed, section);
            }
            AGENTS => {
                let mut rows = std::mem::take(&mut agents);
                listed += merge(&mut rows, section, feed, |_| false, |item| told(item, feed, &[]));
                agents = rows;
                agents_error = error(feed, section);
            }
            _ => {
                let rows = section.items.iter().map(|item| told(item, feed, &agents)).collect();
                let head = Head {
                    id: section.id.clone(), title: section.title.clone(), total: section.total,
                    working: None, error: error(feed, section), folded: false,
                };
                sections.push((head, rows));
            }
        }
    }
    agents.sort_by(|a, b| {
        let since = |item: &WorkItem| {
            let at = item.since.or(item.at).unwrap_or(now);
            if item.state < WorkState::Ready { at } else { -at }
        };
        (a.item.state, since(&a.item), &a.item.title).cmp(&(b.item.state, since(&b.item), &b.item.title))
    });
    let head = |id: &'static str, title: &'static str, total, working, error| {
        Head { id: id.into(), title: title.into(), total, working, error, folded: false }
    };
    let working = Some(agents.iter().filter(|agent| agent.item.state == WorkState::Working).count()).filter(|working| *working < listed);
    sections.splice(0..0, [
        (head(NEEDS, "Needs you", waiting, None, needs_error), needs),
        (head(AGENTS, "Agents", listed, working, agents_error), agents),
    ]);
    let place = |id: &str| prefs.order.iter().position(|known| known == id).unwrap_or(usize::MAX);
    sections.sort_by_key(|(head, _)| place(&head.id));

    let mut shown = Shown { lines: Vec::new(), names: HashMap::new(), prefs, now };
    let lines = &mut shown.lines;
    lines.extend(work.problem.clone().map(Line::Problem));
    lines.extend(work.feeds.iter().filter(|feed| feed.sections.is_empty()).filter_map(|feed| feed.error.clone()).map(Line::Problem));
    let mut hidden = Vec::new();
    for (mut head, rows) in sections {
        if prefs.hidden.iter().any(|id| *id == head.id) {
            hidden.push((head.id, head.title));
            continue;
        }
        head.folded = prefs.folded.iter().any(|id| *id == head.id);
        let (id, folded, total) = (head.id.clone(), head.folded, head.total);
        shown.lines.push(Line::Head(head));
        if folded {
            continue;
        }
        shown.arrange_all(&id, None, rows, total, 0);
    }
    if !hidden.is_empty() {
        shown.lines.push(Line::Hidden(hidden));
    }
    Built { lines: shown.lines, needs: waiting }
}

struct Shown<'a> {
    lines: Vec<Line>,
    /// How many rows have each key: a feed may print one ID twice, and an action belongs to one row.
    names: HashMap<SharedString, usize>,
    prefs: &'a WorkPanel,
    now: i64,
}

impl Shown<'_> {
    /// Adds the `rows` of a section that has `total` in all.
    fn arrange_all(&mut self, prefix: &str, parent: Option<&str>, rows: Vec<Source>, total: usize, depth: u8) {
        let count: usize = rows.iter().map(|row| leaves(std::slice::from_ref(&row.item))).sum();
        self.arrange(prefix, parent, rows, depth);
        if total > count {
            self.lines.push(Line::More(total - count, depth));
        }
    }

    /// Adds `rows` and what the open ones hold. What `parent` says already, they do not repeat.
    fn arrange(&mut self, prefix: &str, parent: Option<&str>, rows: Vec<Source>, depth: u8) {
        for Source { item, spot, color: mark, feed, board } in rows {
            let project = board.as_ref().or(item.project.as_ref())
                .filter(|project| !names(&item.title, project) && parent.is_none_or(|parent| !names(parent, project))
                    && ![&item.status, &item.detail].contains(&&Some((*project).clone())));
            let mut about = String::new();
            let status = item.status.as_ref().filter(|status| !shown(item.state, status));
            for part in [status, item.detail.as_ref(), project].into_iter().flatten() {
                if !about.is_empty() {
                    about.push_str("  ·  ");
                }
                about.push_str(part);
            }
            let mut key = SharedString::from(format!("{prefix}/{}", item.id));
            let known = self.names.entry(key.clone()).or_insert(0);
            *known += 1;
            if *known > 1 {
                key = format!("{key}\u{1f}{known}").into();
            }
            let open = item.folds() && self.prefs.unfolded.iter().any(|open| *open == key);
            let rows = |items: &[Arc<WorkItem>]| items.iter().map(|item| Source {
                item: item.clone(), spot: Spot::Feed, color: color(item.state), feed: feed.clone(), board: None,
            }).collect::<Vec<_>>();
            self.lines.push(Line::Row(Row {
                key: key.clone(),
                about: about.into(),
                time: item.at.map_or_else(SharedString::default, |at| age(at, self.now)),
                color: mark,
                item: item.clone(), spot, feed: feed.clone(), depth, open,
            }));
            if !open {
                continue;
            }
            self.arrange(&key, Some(&item.title), rows(&item.items), depth + 1);
            for section in &item.sections {
                let key = SharedString::from(format!("{key}/{}", section.id));
                let folded = self.prefs.folded.iter().any(|folded| *folded == key);
                let (title, total) = (section.title.clone(), section.total);
                let since = section.as_of.map_or_else(SharedString::default, |since| age(since, self.now));
                let error = section.error.clone().map(|error| (error, since));
                self.lines.push(Line::Part(Part { key: key.clone(), title, total, error, folded, depth: depth + 1 }));
                if folded {
                    continue;
                }
                let more = SharedString::from(format!("{key}{REST}"));
                let long = section.items.len() > FEW + 1;
                let whole = !long || self.prefs.unfolded.iter().any(|open| *open == more);
                if whole {
                    self.arrange_all(&key, Some(&item.title), rows(&section.items), total, depth + 1);
                } else {
                    self.arrange(&key, Some(&item.title), rows(&section.items[..FEW]), depth + 1);
                }
                if long {
                    let count = (!whole).then(|| leaves(&section.items[FEW..]));
                    self.lines.push(Line::Rest { key: more, count, depth: depth + 1 });
                }
            }
        }
    }
}

pub(super) struct Work {
    pub(super) open: bool,
    settings: Arc<Settings>,
    prefs: WorkPanel,
    /// What the user changed here, until the settings file has it.
    unsaved: Option<Instant>,
    /// Where a drag of the edge began, and the width then.
    sizing: Option<(f32, f32)>,
    /// What `lines` was built from.
    stamp: u64,
    changes: u64,
    lines: Vec<Line>,
    pub(super) needs: usize,
    cursor: Option<SharedString>,
    /// The line that had the highlight.
    at: usize,
    /// The button that has the keys on the highlighted row, and which of the row's it is.
    button: Option<(usize, Button)>,
    /// Set by [`Self::reveal`] when the user interacts with or submits an answer on the highlighted
    /// ask in the work panel, never by ordinary cursor movement or external board updates.
    answer_engaged: Cell<bool>,
    /// The open ask that just left when [`Self::follow_ask`] cleared the highlight after panel
    /// answer activity, until [`Viewer::refresh_work`] inspects the new scene.
    answered_ask: Option<String>,
    /// For how many more frames to bring the highlighted row into view: its height is only known once
    /// it was drawn.
    reveal: Cell<u8>,
    /// Whether the next reveal should anchor the highlighted row's section header at the top of the
    /// list (used when handing off from the last answered ask to finished work).
    reveal_top: Cell<bool>,
    list: ListState,
    /// The tiles of the shown board that had a row in view when the list was last drawn.
    in_view: Vec<SharedString>,
    hosts: HashMap<Link, HostWork>,
    running: Option<Running>,
    tickets: u64,
    pictures: Vec<Picture>,
    clock: Option<Task<()>>,
}

impl Default for Work {
    fn default() -> Self {
        let settings = settings::get();
        Self {
            open: settings.work_panel.open,
            prefs: settings.work_panel.clone(),
            settings,
            unsaved: None,
            sizing: None,
            stamp: 0,
            changes: 0,
            lines: Vec::new(),
            needs: 0,
            cursor: None,
            at: 0,
            button: None,
            answer_engaged: Cell::new(false),
            answered_ask: None,
            reveal: Cell::new(0),
            reveal_top: Cell::new(false),
            list: ListState::new(0, ListAlignment::Top, px(120.)),
            in_view: Vec::new(),
            hosts: HashMap::new(),
            running: None,
            tickets: 0,
            pictures: Vec::new(),
            clock: None,
        }
    }
}

impl Work {
    pub(super) fn width(&self, window: f64) -> f64 {
        if self.open { self.open_width(window) } else { 0. }
    }

    /// The width it takes, or would if it opened now.
    pub(super) fn open_width(&self, window: f64) -> f64 {
        f64::from(self.prefs.width.clamp(MIN_WIDTH, MAX_WIDTH)).min(window)
    }

    pub(super) fn side(&self) -> Side {
        self.prefs.side
    }

    pub(super) fn highlighted(&self) -> bool {
        self.cursor.is_some()
    }

    pub(super) fn reveal(&self) {
        self.reveal.set(2);
        if self.cursor.as_deref().is_some_and(|key| key.strip_prefix(NEEDS).is_some_and(|rest| rest.starts_with('/'))) {
            self.answer_engaged.set(true);
        }
    }

    fn line(&self, key: &str) -> Option<usize> {
        self.lines.iter().position(|line| line.key().is_some_and(|known| known.as_ref() == key))
    }

    fn row(&self, key: &str) -> Option<&Row> {
        match &self.lines[self.line(key)?] {
            Line::Row(row) => Some(row),
            _ => None,
        }
    }

    /// Whether the open panel has a row in view for the tile `id` of the shown board.
    pub(super) fn shows(&self, id: &str) -> bool {
        self.open && self.in_view.iter().any(|shown| shown == id)
    }

    /// The tiles of the shown board with a row in view, now that the list is laid out.
    fn tiles_in_view(&self) -> Vec<SharedString> {
        let bottom = self.list.viewport_bounds().bottom();
        self.lines.iter().enumerate().filter_map(|(at, line)| match line {
            Line::Row(Row { spot: Spot::Ask(None) | Spot::Tile(None), item, .. }) => {
                item.object.clone().filter(|_| self.list.bounds_for_item(at).is_some_and(|row| row.bottom() <= bottom))
            }
            _ => None,
        }).collect()
    }

    /// The highlight of the shown board's asks moved to `id`.
    pub(super) fn follow_ask(&mut self, id: Option<&str>) {
        let left = id.is_none().then(|| {
            self.cursor.as_deref().and_then(|key| key.strip_prefix(NEEDS)?.strip_prefix('/')).map(str::to_owned)
        }).flatten();
        let engaged = self.answer_engaged.get();
        self.highlight(id.map(|id| format!("{NEEDS}/{id}").into()));
        if engaged {
            self.answered_ask = left;
        }
    }

    fn clear_panel_answer(&mut self) {
        self.answer_engaged.set(false);
        self.answered_ask = None;
    }

    fn highlight(&mut self, key: Option<SharedString>) {
        if self.cursor != key {
            self.cursor = key;
            self.button = None;
            self.clear_panel_answer();
        }
        if let Some(at) = self.cursor.as_ref().and_then(|key| self.line(key)) {
            self.at = at;
        }
        self.reveal.set(2);
        self.reveal_top.set(false);
    }

    /// Where to anchor the top of the list when jumping directly to `line`: include an immediately
    /// preceding section header so the user sees which section the highlighted row belongs to.
    fn top_anchor(&self, line: usize) -> usize {
        if line > 0 && matches!(self.lines.get(line - 1), Some(Line::Head(_))) {
            line - 1
        } else {
            line
        }
    }

    /// Scrolls the list so `line` is visible, even across items that GPUI has not measured yet.
    /// `ListState::scroll_to_reveal_item` treats unmeasured items as zero-height, so jumping across
    /// many unmeasured rows (such as from `Needs you` past `Agents` and corrections to `To look at`)
    /// only inches forward by the overdraw margin; anchor directly with `scroll_to` instead.
    fn reveal_line(&self, line: usize) {
        if self.reveal_top.replace(false) {
            self.list.scroll_to(ListOffset { item_ix: self.top_anchor(line), offset_in_item: px(0.) });
            return;
        }
        let scroll_top = self.list.logical_scroll_top();
        if line < scroll_top.item_ix {
            self.list.scroll_to_reveal_item(line);
            return;
        }
        let measured = (scroll_top.item_ix..=line).all(|ix| self.list.bounds_for_item(ix).is_some());
        if !measured {
            self.list.scroll_to(ListOffset { item_ix: self.top_anchor(line), offset_in_item: px(0.) });
            return;
        }
        let viewport = self.list.viewport_bounds();
        if let Some(bounds) = self.list.bounds_for_item(line) {
            if bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom() {
                return;
            }
            if viewport.size.height > px(0.) && bounds.size.height >= viewport.size.height {
                self.list.scroll_to(ListOffset { item_ix: line, offset_in_item: px(0.) });
                return;
            }
        }
        self.list.scroll_to_reveal_item(line);
    }

    /// Shows `lines` in place of the ones shown, which keep their scroll position.
    fn install(&mut self, lines: Vec<Line>) {
        let same = |(old, new): &(&Line, &Line)| old.same(new);
        let first = self.lines.iter().zip(&lines).take_while(same).count();
        let last = self.lines[first..].iter().rev().zip(lines[first..].iter().rev()).take_while(same).count();
        let (old, new) = (first..self.lines.len() - last, lines.len() - last - first);
        if !old.is_empty() || new > 0 {
            self.list.splice(old, new);
        }
        self.lines = lines;
        // The keys do not go over to another button that takes the place of the one they were on.
        let row = self.cursor.as_deref().and_then(|key| self.row(key));
        if self.button.as_ref().is_some_and(|(at, button)| row.and_then(|row| buttons(row).nth(*at)).as_ref() != Some(button)) {
            self.button = None;
        }
    }

    /// Runs the command of a button on the row `key` of the host `link`, unless one of that row's
    /// runs already: also one that was started before the panel closed or the link went.
    fn act(&mut self, link: &Link, key: SharedString, label: SharedString, command: Arc<[String]>, feed: Arc<[String]>) {
        let host = self.hosts.entry(link.clone()).or_default();
        if host.pending.contains_key(&key) {
            return;
        }
        self.tickets += 1;
        let ticket = self.tickets;
        let running = self.running.as_ref().filter(|running| running.link == *link);
        if running.is_some_and(|running| running.acts.try_send(WorkAct { ticket, feed, command }).is_ok()) {
            host.refused.remove(&key);
            host.pending.insert(key, (ticket, label));
        } else {
            host.refused.insert(key, "Host disconnected".into());
        }
    }

    /// Takes what the commands on `link` told, and returns whether it changes what shows. `follower` is what its
    /// [`Running`] has as `ended`.
    fn take(&mut self, link: &Link, follower: &Receiver<()>, update: WorkUpdate) -> bool {
        // One that was replaced ends later, and what it read is older. Its actions have only it to tell how they ended.
        let current = self.running.as_ref().is_some_and(|running| running.ended.same_channel(follower));
        match update {
            WorkUpdate::Acted { ticket, outcome: Ok(()) } if !current && self.read_after(link, ticket).is_some() => return false,
            WorkUpdate::Acted { .. } => {}
            _ if !current => return false,
            _ => {}
        }
        let host = self.hosts.entry(link.clone()).or_default();
        match update {
            WorkUpdate::Feeds(Ok(feeds)) => {
                let same = host.problem.is_none() && host.feeds.iter().map(|feed| &feed.run).eq(feeds.iter().map(|feed: &WorkFeed| &feed.run));
                let mut old = std::mem::take(&mut host.feeds);
                host.feeds.extend(feeds.into_iter().map(|feed| match old.iter().position(|known| known.run == feed.run) {
                    Some(index) => old.swap_remove(index),
                    None => Feed { run: feed.run, sections: Vec::new(), error: None, read: None },
                }));
                host.problem = None;
                !same
            }
            WorkUpdate::Feeds(Err(problem)) => {
                host.problem = Some(problem.into());
                true
            }
            WorkUpdate::Read { feed, sections } => {
                let Some(feed) = host.feeds.iter_mut().find(|known| known.run == feed) else { return false };
                match sections {
                    Ok(sections) => {
                        feed.read = Some(now());
                        let changed = feed.error.take().is_some() || feed.sections != sections;
                        feed.sections = sections;
                        changed
                    }
                    Err(error) => feed.error.replace(error.clone().into()).is_none_or(|old| old != error),
                }
            }
            WorkUpdate::Acted { ticket, outcome } => host.acted(ticket, outcome),
        }
    }

    /// The commands that run on `link` now may have read the feed of the action `ticket` before it ended. They read
    /// it again, and then tell that it ended.
    fn read_after(&self, link: &Link, ticket: u64) -> Option<()> {
        let running = self.running.as_ref().filter(|running| running.link == *link)?;
        let (key, _) = self.hosts.get(link)?.pending.iter().find(|(_, (known, _))| *known == ticket)?;
        let feed = self.row(key)?.feed.clone()?;
        running.acts.try_send(WorkAct { ticket, feed, command: [].into() }).ok()
    }

    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        self.pictures.clear();
        let ended = self.running.take().map(|running| running.ended);
        async move {
            if let Some(ended) = ended {
                let _ = ended.recv().await;
            }
        }
    }
}

fn is_review_head(head: &Head) -> bool {
    head.id.as_ref() == REVIEW || head.title.eq_ignore_ascii_case("To look at")
}

/// Whether a work-panel row can be acted on or inspected in place when highlighted.
fn actionable(row: &Row, tile_open: impl Fn(&str) -> bool) -> bool {
    row.spot != Spot::Feed
        || row.item.folds()
        || unfolds(&row.item)
        || buttons(row).next().is_some()
        || row.item.url.as_deref().is_some_and(web)
        || row.item.object.as_deref().is_some_and(tile_open)
}

/// Where the work panel should focus after a question is answered from it and no open ask
/// remains on the shown board: another open ask first, then the first actionable "To look at"
/// row, then the first actionable finished-work row, and finally a folded "To look at" section.
fn post_answer_target(lines: &[Line], tile_open: impl Fn(&str) -> bool) -> Option<SharedString> {
    let mut other_ask = None;
    let mut review_row = None;
    let mut finished_row = None;
    let mut folded_review = None;
    let mut section: Option<(&str, bool)> = None;
    for line in lines {
        match line {
            Line::Head(head) => {
                let review = is_review_head(head);
                section = Some((head.id.as_ref(), review));
                if review && head.folded && head.total > 0 && folded_review.is_none() {
                    folded_review = Some(head.id.clone());
                }
            }
            Line::Row(row) => {
                if matches!(row.spot, Spot::Ask(_)) && other_ask.is_none() {
                    other_ask = Some(row.key.clone());
                    continue;
                }
                if !actionable(row, &tile_open) {
                    continue;
                }
                let (section_id, in_review) = section.unwrap_or(("", false));
                if in_review {
                    if review_row.is_none() {
                        review_row = Some(row.key.clone());
                    }
                } else if section_id != NEEDS
                    && matches!(row.item.state, WorkState::Done | WorkState::Ready)
                    && finished_row.is_none()
                {
                    finished_row = Some(row.key.clone());
                }
            }
            _ => {}
        }
    }
    other_ask.or(review_row).or(finished_row).or(folded_review)
}

#[derive(Clone, Copy)]
enum Listed {
    Hidden,
    Folded,
    Unfolded,
}

/// A button of a row, with all that it does: by the time it is pressed, the row may offer something else.
#[derive(Clone, Debug, PartialEq)]
enum Button {
    Act { label: SharedString, command: Arc<[String]>, feed: Arc<[String]> },
    Copy(SharedString),
    Open(SharedString),
}

impl Button {
    fn label(&self) -> SharedString {
        match self {
            Self::Act { label, .. } => label.clone(),
            Self::Copy(_) => "Copy".into(),
            Self::Open(_) => "Open".into(),
        }
    }
}

/// The buttons of a row, from left to right.
fn buttons(row: &Row) -> impl Iterator<Item = Button> {
    let item = &row.item;
    let actions = row.feed.iter().flat_map(|feed| item.actions.iter().take(ACTIONS).map(|action| Button::Act {
        label: action.label.clone(), command: action.command.clone(), feed: feed.clone(),
    }));
    let copy = item.copy.clone().map(Button::Copy);
    // A press on any other row opens its page.
    let open = item.url.clone().filter(|_| item.object.is_some() || item.folds()).map(Button::Open);
    actions.chain(copy).chain(open)
}

/// Whether a row has more to show below its lines while it is highlighted.
fn unfolds(item: &WorkItem) -> bool {
    !item.steps.is_empty() || item.image.is_some() || item.video.is_some()
}

fn icon(state: WorkState) -> Icon {
    match state {
        WorkState::NeedsYou => icons::NEEDS_YOU,
        WorkState::Failed => icons::FAILED,
        WorkState::Working => icons::WORKING,
        WorkState::Waiting => icons::WAITING,
        WorkState::Ready => icons::READY,
        WorkState::Done => icons::CHECK,
        WorkState::Idle => icons::IDLE,
    }
}

impl Viewer {
    /// Opens the panel with the keyboard in it, or closes it, for this launch and the next.
    pub(super) fn toggle_work(&mut self, cx: &mut Context<Self>) {
        let open = !self.work.open;
        self.work.open = open;
        self.work.clear_panel_answer();
        self.set_drawer(open);
        self.work.prefs.open = open;
        self.keep_work(&["workPanel", "open"], json!(open), cx);
        self.sync_work(cx);
    }

    /// Writes a change of the panel's settings, which it shows already.
    fn keep_work(&mut self, path: &'static [&'static str], value: Value, cx: &mut Context<Self>) {
        self.work.unsaved = Some(Instant::now());
        self.work.changes += 1;
        self.set(path, Some(value), cx);
        cx.notify();
    }

    /// Puts `id` in one of the panel's lists, or takes it out.
    fn toggle_in(&mut self, listed: Listed, id: &str, cx: &mut Context<Self>) {
        let prefs = &mut self.work.prefs;
        let (ids, path): (_, &'static [&'static str]) = match listed {
            Listed::Hidden => (&mut prefs.hidden, &["workPanel", "hidden"]),
            Listed::Folded => (&mut prefs.folded, &["workPanel", "folded"]),
            Listed::Unfolded => (&mut prefs.unfolded, &["workPanel", "unfolded"]),
        };
        match ids.iter().position(|known| known == id) {
            Some(index) => drop(ids.remove(index)),
            None => ids.push(id.to_owned()),
        }
        ids.drain(..ids.len().saturating_sub(KEPT));
        let value = json!(ids);
        self.keep_work(path, value, cx);
    }

    fn move_section(&mut self, id: &str, up: bool, cx: &mut Context<Self>) {
        let mut order: Vec<_> = self.work.lines.iter()
            .filter_map(|line| if let Line::Head(head) = line { Some(head.id.to_string()) } else { None })
            .collect();
        let Some(at) = order.iter().position(|known| known == id) else { return };
        let Some(to) = (if up { at.checked_sub(1) } else { Some(at + 1).filter(|to| *to < order.len()) }) else { return };
        order.swap(at, to);
        order.extend(self.work.prefs.hidden.iter().cloned());
        let value = json!(order);
        self.work.prefs.order = order;
        self.keep_work(&["workPanel", "order"], value, cx);
    }

    /// Starts or stops the host's commands: they run while the panel shows a live board.
    pub(super) fn sync_work(&mut self, cx: &mut Context<Self>) {
        // A test's board is on this machine, whose user's commands are none of its business.
        let link = self.live.as_ref().map(|live| live.link())
            .filter(|_| !cfg!(test) && self.work.open && matches!(self.availability, Availability::Live));
        if self.work.running.as_ref().map(|running| &running.link) == link {
            return;
        }
        let link = link.cloned();
        // Closing `acts` ends the old one, which still tells how each action ended.
        self.work.running = None;
        let Some(link) = link else { return };
        let (acts, queue) = channel::unbounded();
        let (send, updates) = channel::unbounded();
        let Some(work) = follow_work(&link, queue, send) else { return };
        let (alive, ended) = channel::bounded(1);
        cx.background_executor()
            .spawn(async move {
                work.await;
                drop(alive);
            })
            .detach();
        let (from, follower) = (link.clone(), ended.clone());
        cx.spawn(async move |this, cx| {
            while let Ok(update) = updates.recv().await {
                if this.update(cx, |viewer, cx| viewer.work_update(&from, &follower, update, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
        self.work.running = Some(Running { link, acts, ended });
    }

    fn work_update(&mut self, link: &Link, follower: &Receiver<()>, update: WorkUpdate, cx: &mut Context<Self>) {
        if self.work.take(link, follower, update) {
            self.work.changes += 1;
            cx.notify();
        }
    }

    /// Takes up what the settings file says now, before the board is given the room beside the panel.
    pub(super) fn follow_work_settings(&mut self) {
        let settings = settings::get();
        if Arc::ptr_eq(&settings, &self.work.settings)
            // A change made here is ahead of the file, which for a moment says what came before it.
            || self.work.unsaved.is_some_and(|since| since.elapsed() <= SAVED)
        {
            return;
        }
        let (work, new) = (&mut self.work, &settings.work_panel);
        if work.prefs != *new {
            if work.prefs.open != new.open {
                work.open = new.open;
            }
            work.prefs = new.clone();
            work.changes += 1;
        }
        work.unsaved = None;
        work.settings = settings;
    }

    /// Keeps panel-answer tracking aligned with the active panel draft so only an answer submitted
    /// from the work panel — never a discarded, dismissed, failed, or tile-side answer — hands
    /// focus to finished work when the final open ask leaves.
    fn sync_panel_answer(&mut self) {
        if !self.work.open || !self.drawer || self.answering.place != Place::Panel {
            self.work.clear_panel_answer();
            return;
        }
        if let Some(id) = self.drawer_cursor.as_deref() {
            match self.answering.draft(id) {
                Some(draft) if draft.busy() && !draft.dismissed() => self.work.answer_engaged.set(true),
                Some(draft) if draft.dismissed() || matches!(draft.phase, Phase::Failed(_)) => {
                    self.work.answer_engaged.set(false);
                }
                None => self.work.answer_engaged.set(false),
                Some(_) => {}
            }
        }
    }

    /// Brings the panel's lines up to date with the boards, the feeds and the clock.
    pub(super) fn refresh_work(&mut self) {
        self.sync_panel_answer();
        let now = now();
        let mut stamp = DefaultHasher::new();
        (self.generation, self.work.changes, self.work.open).hash(&mut stamp);
        if self.work.open {
            now.div_euclid(60).hash(&mut stamp);
        }
        for tab in self.board_tabs.work() {
            (tab.shown, tab.title, Arc::as_ptr(tab.items).addr(), tab.items.len(), Arc::as_ptr(tab.agents).addr()).hash(&mut stamp);
        }
        let stamp = stamp.finish();
        if stamp == self.work.stamp && self.work.answered_ask.is_none() {
            return;
        }
        self.work.stamp = stamp;
        let shown = self.board_tabs.active_key().is_some();
        // A captured board has no tab.
        let captured = self.scene.as_ref().filter(|_| !shown).map(|scene| {
            (super::attention::items(scene), super::attention::agents(scene.on_board(), &[]))
        });
        let mut boards: Vec<_> = captured.iter()
            .map(|(items, agents)| Board { key: None, title: "", items, agents })
            .chain(self.board_tabs.work().map(|tab| Board {
                key: (!tab.shown).then_some(tab.key), title: tab.title, items: tab.items, agents: tab.agents,
            }))
            .collect();
        boards.sort_by_key(|board| board.key.is_some());
        let none = HostWork::default();
        let host = self.live.as_ref().and_then(|live| self.work.hosts.get(live.link())).unwrap_or(&none);
        let answered = |object: &str| self.scene.as_ref().is_some_and(|scene| {
            scene.object(object).is_some_and(|object| object.kind == Kind::Question)
                && !scene.asks.iter().any(|ask| ask.id == object)
        });
        let Built { lines, needs } = build(&boards, host, &self.work.prefs, now, answered);
        self.work.needs = needs;
        self.work.install(lines);
        let work = &mut self.work;
        if let Some(host) = self.live.as_ref().and_then(|live| work.hosts.get_mut(live.link())) {
            host.refused.retain(|key, _| work.lines.iter().any(|line| line.key() == Some(key)));
        }
        let Some(cursor) = work.cursor.clone() else {
            if let Some(left) = work.answered_ask.take() {
                let answered = self.work.open
                    && self.drawer
                    && self.answering.place == Place::Panel
                    && self.scene.as_ref().is_some_and(|scene| {
                        !scene.asks.iter().any(|ask| ask.id == left) && Self::ask_answered(scene, &left)
                    });
                if answered {
                    let target = post_answer_target(&self.work.lines, |id| {
                        self.scene.as_ref().is_some_and(|scene| scene.object(id).is_some())
                            || self.board_tabs.work().any(|tab| tab.items.iter().any(|item| item.id() == id))
                    });
                    if let Some(target) = target {
                        self.highlight_work(Some(target));
                        self.work.reveal_top.set(true);
                    }
                }
            }
            return;
        };
        if let Some(at) = work.line(&cursor) {
            work.at = at;
            return;
        }
        // A closed board lists nothing until it opens again, and then the answer goes on: until then
        // what the user types for it is no shortcut.
        if !matches!(self.availability, Availability::Live)
            && self.drawer_cursor.as_deref().is_some_and(|ask| self.answering.composing(ask))
        {
            return;
        }
        // A row that leaves hands the highlight to the one that takes its place, if any does.
        let next = work.lines.iter().skip(work.at).find(|line| !matches!(line, Line::Part(_))).and_then(Line::key).cloned();
        self.highlight_work(next.filter(|_| self.drawer));
    }

    fn ask_answered(scene: &Scene, id: &str) -> bool {
        scene
            .object(id)
            .and_then(|object| scene.asked(object))
            .and_then(|asked| asked.outcome)
            .is_some_and(|outcome| outcome.ending == Ending::Answered)
    }

    fn highlight_work(&mut self, key: Option<SharedString>) {
        let ask = key.as_deref().and_then(|key| match self.work.row(key)? {
            Row { spot: Spot::Ask(None), item, .. } => ask_index(self.open_asks(), item.object.as_deref()),
            _ => None,
        });
        if ask.is_some() {
            return self.focus_drawer(ask);
        }
        self.drawer_cursor = None;
        self.answering.highlight(None);
        self.work.highlight(key);
    }

    pub(super) fn step_work(&mut self, previous: bool) {
        self.refresh_work();
        let lines = &self.work.lines;
        let stops: Vec<_> = lines.iter().enumerate().filter(|(_, line)| line.key().is_some()).map(|(index, _)| index).collect();
        let here = self.work.cursor.as_deref().and_then(|key| self.work.line(key));
        let next = match (here, previous) {
            (None, false) => stops.first(),
            (None, true) => stops.last(),
            (Some(here), false) => stops.iter().find(|stop| **stop > here).or(stops.first()),
            (Some(here), true) => stops.iter().rev().find(|stop| **stop < here).or(stops.last()),
        };
        let key = next.and_then(|&next| lines[next].key().cloned());
        self.highlight_work(key);
    }

    /// Moves the keys to the highlighted row's next button, or back to the row after the last.
    pub(super) fn step_work_button(&mut self, previous: bool) {
        let Some(row) = self.work.cursor.as_deref().and_then(|key| self.work.row(key)) else { return };
        let count = buttons(row).count();
        let next = match (self.work.button.as_ref().map(|(at, _)| *at), previous) {
            (None, false) => Some(0),
            (None, true) => count.checked_sub(1),
            (Some(at), false) => Some(at + 1),
            (Some(at), true) => at.checked_sub(1),
        };
        self.work.button = next.and_then(|at| Some((at, buttons(row).nth(at)?)));
    }

    /// Shows what is behind the highlighted line `key`, which is no row, and highlights the first of it.
    fn show_behind(&mut self, key: &str, cx: &mut Context<Self>) {
        let at = self.work.line(key);
        let rest = at.and_then(|at| if let Line::Rest { count, .. } = &self.work.lines[at] { Some(count.is_some()) } else { None });
        self.toggle_in(if rest.is_some() { Listed::Unfolded } else { Listed::Folded }, key, cx);
        self.refresh_work();
        if let Some(at) = at.filter(|_| rest != Some(false)) {
            let first = self.work.lines[at..].iter().find_map(Line::key).cloned();
            self.highlight_work(first);
        }
    }

    /// Folds the highlighted group, or the section that the highlight is in, or unfolds what it is on.
    pub(super) fn fold_work(&mut self, fold: bool, cx: &mut Context<Self>) {
        self.refresh_work();
        let Some(key) = self.work.cursor.clone() else { return };
        match self.work.row(&key) {
            None if !fold => self.show_behind(&key, cx),
            Some(row) if row.item.folds() && row.open == fold => self.toggle_in(Listed::Unfolded, &key, cx),
            // First the open row that it is in, then the section.
            Some(Row { depth: 1.., .. }) if fold => {
                let above = self.work.lines[..self.work.at].iter().rev();
                let depth = self.work.row(&key).map_or(0, |row| row.depth);
                let parent = above.filter_map(|line| if let Line::Row(row) = line { Some(row) } else { None })
                    .find(|row| row.depth < depth).map(|row| row.key.clone());
                if let Some(parent) = parent {
                    self.toggle_in(Listed::Unfolded, &parent, cx);
                    self.refresh_work();
                    self.highlight_work(Some(parent));
                }
            }
            Some(_) if fold => {
                let above = self.work.lines[..self.work.at].iter().rev();
                let section = above.filter_map(|line| if let Line::Head(head) = line { Some(head.id.clone()) } else { None }).next();
                if let Some(section) = section {
                    self.toggle_in(Listed::Folded, &section, cx);
                    self.refresh_work();
                    self.highlight_work(Some(section));
                }
            }
            _ => {}
        }
    }

    /// Enter on the highlight, or a press on its row.
    pub(super) fn activate_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on_button = self.work.button.is_some();
        self.refresh_work();
        let Some(key) = self.work.cursor.clone() else { return };
        if on_button {
            // One that left its row since it was drawn does nothing any more, and neither does the row.
            if let Some((_, button)) = self.work.button.clone() {
                self.press_work(key, button, cx);
            }
            return cx.notify();
        }
        let Some(row) = self.work.row(&key) else {
            return self.show_behind(&key, cx);
        };
        let item = row.item.clone();
        let object = item.object.as_deref();
        match row.spot.clone() {
            Spot::Ask(None) => {
                if let Some(index) = ask_index(self.open_asks(), object) {
                    self.activate_ask(index, self.viewport(window));
                }
            }
            Spot::Ask(Some(board)) => self.land_on_tab(board, Landing::Visit(item.id.to_string()), window, cx),
            Spot::Tile(board) => self.go_to_tile(board, object.unwrap_or_default(), window, cx),
            Spot::Feed if item.folds() => self.toggle_in(Listed::Unfolded, &key, cx),
            Spot::Feed => {
                let here = object.filter(|id| self.scene.as_ref().is_some_and(|scene| scene.object(id).is_some()));
                let there = object.and_then(|id| {
                    self.board_tabs.work().find(|tab| tab.items.iter().any(|item| item.id() == id)).map(|tab| tab.key.clone())
                });
                if let Some(id) = here {
                    self.go_to_tile(None, id, window, cx);
                } else if let Some(board) = there {
                    self.go_to_tile(Some(board), object.unwrap(), window, cx);
                } else if let Some(url) = item.url.as_deref().filter(|url| web(url)) {
                    cx.open_url(url);
                } else if object.is_some() {
                    self.edits.notice = Some("That tile is on no open board.".into());
                }
            }
        }
        cx.notify();
    }

    pub(super) fn go_to_tile(&mut self, board: Option<BoardKey>, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(board) = board {
            return self.land_on_tab(board, Landing::Tile(id.to_owned()), window, cx);
        }
        if !self.availability.records_navigation() || self.navigation_takes_text() || self.drag.is_some() {
            return;
        }
        let Some(scene) = &self.scene else { return };
        if let Some((item, camera)) = self.attention_destination(scene, id, self.camera, window) {
            self.visit_needs_you(item, camera, self.attention_origin(), None, window, cx);
        } else if let Some(camera) = self.tile_destination(scene, id, self.camera, window) {
            self.visit_tile(id, camera, self.attention_origin(), None, window, cx);
        }
    }

    /// Where the camera shows the tile `id` of `scene`, from `camera`.
    pub(super) fn tile_destination(
        &self, scene: &easl_desktop::Scene, id: &str, camera: easl_desktop::Camera, window: &Window,
    ) -> Option<easl_desktop::Camera> {
        let object = scene.object(id).filter(|object| object.drawable_frame().is_some())?;
        let mut viewport = self.viewport(window);
        viewport.h = (viewport.h - self.composer_dock_height_on(Some(scene))).max(0.);
        nav_history::present(camera, scene, object, viewport, true)
    }

    fn press_work(&mut self, key: SharedString, button: Button, cx: &mut Context<Self>) {
        match button {
            Button::Copy(text) => {
                let written = clipboard::write(cx, text.into());
                cx.spawn(async move |this, cx| {
                    let notice = if written.await { "Copied." } else { "Copy failed." };
                    let _ = this.update(cx, |viewer, cx| {
                        viewer.edits.notice = Some(notice.into());
                        cx.notify();
                    });
                })
                .detach();
            }
            Button::Open(url) => {
                if web(&url) {
                    cx.open_url(&url);
                }
            }
            Button::Act { label, command, feed } => {
                if let Some(live) = &self.live {
                    self.work.act(live.link(), key, label, command, feed);
                }
                cx.notify();
            }
        }
    }

    /// A press in the panel, or on what stands for one of its rows, takes the keyboard off the board. Says
    /// whether it was one to act on.
    pub(super) fn press_panel(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        cx.stop_propagation();
        cx.notify();
        let overlay = std::mem::take(&mut self.overlay_click);
        self.dismiss_browser_address(window, cx);
        if self.dialogs().into_iter().any(|open| open) || event.click_count > 1 && overlay {
            return false;
        }
        self.keyboard.focus(window, cx);
        self.release_composer();
        self.terminals.blur();
        self.browsers.blur();
        self.attention.focus_tile = None;
        event.click_count == 1
    }

    fn press_row(&mut self, key: SharedString, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The second press of a double click lands where the first did, which may have moved the row.
        if !self.press_panel(event, window, cx) {
            return;
        }
        // Off its controls, a press takes the keys from an answer, as one beside a text field does.
        self.answering.release();
        let first = self.work.cursor.as_ref() != Some(&key);
        self.highlight_work(Some(key.clone()));
        self.work.button = None;
        let opens = self.work.row(&key).is_some_and(|row| {
            first && unfolds(&row.item) && row.item.object.is_none() && !row.item.folds()
        });
        if !opens {
            self.activate_work(window, cx);
        }
    }

    /// The panel's edge follows the pointer.
    pub(super) fn size_work(&mut self, x: f32, dragging: bool, cx: &mut Context<Self>) -> bool {
        let Some((start, width)) = self.work.sizing else { return false };
        if dragging {
            let by = if self.work.prefs.side == Side::Left { x - start } else { start - x };
            self.work.prefs.width = (width + by).clamp(MIN_WIDTH, MAX_WIDTH).round();
            cx.notify();
        } else {
            self.work.sizing = None;
            let width = self.work.prefs.width;
            self.keep_work(&["workPanel", "width"], json!(width), cx);
        }
        true
    }

    /// Draws the panel again at the next minute, when its times read otherwise.
    fn follow_clock(&mut self, cx: &mut Context<Self>) {
        if self.work.clock.is_some() {
            return;
        }
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let wait = Duration::from_secs(60) - Duration::from_nanos((since.as_nanos() % 60_000_000_000) as u64);
        let timer = cx.background_executor().timer(wait + Duration::from_millis(5));
        self.work.clock = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.work.clock = None;
                cx.notify();
            });
        }));
    }

    pub(super) fn work_panel(&mut self, width: f64, window: &mut Window, cx: &mut Context<Self>) -> Div {
        self.follow_clock(cx);
        self.show_picture(window, cx);
        if self.work.reveal.get() > 0 {
            self.work.reveal.set(self.work.reveal.get() - 1);
            if let Some(line) = self.work.cursor.as_deref().and_then(|key| self.work.line(key)) {
                self.work.reveal_line(line);
            }
            if self.work.reveal.get() > 0 {
                window.request_animation_frame();
            }
        }
        let left = self.work.prefs.side == Side::Left;
        let edge = div()
            .id("work-edge")
            .group("work-edge")
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(7.))
            .map(|edge| if left { edge.right(px(-3.)) } else { edge.left(px(-4.)) })
            .flex()
            .justify_center()
            .cursor(gpui::CursorStyle::ResizeColumn)
            .child(div().w(px(2.)).h_full().group_hover("work-edge", |line| line.bg(rgb(OUTLINE)))
                .when(self.work.sizing.is_some(), |line| line.bg(rgb(ACCENT))))
            .on_mouse_down(MouseButton::Left, cx.listener(|viewer, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                if event.click_count == 2 {
                    viewer.work.sizing = None;
                    viewer.work.prefs.width = WorkPanel::default().width;
                    viewer.keep_work(&["workPanel", "width"], json!(WorkPanel::default().width), cx);
                } else {
                    viewer.work.sizing = Some((event.position.x.into(), viewer.work.prefs.width.clamp(MIN_WIDTH, MAX_WIDTH)));
                }
            }));
        let look = cx.listener(|viewer: &mut Viewer, _: &(), window, _| {
            let shown = viewer.work.tiles_in_view();
            if viewer.work.in_view != shown {
                viewer.work.in_view = shown;
                window.request_animation_frame();
            }
        });
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .map(|panel| if left { panel.left_0().border_r_1() } else { panel.right_0().border_l_1() })
            .w(pixels(width))
            .flex()
            .flex_col()
            .border_color(rgb(HAIRLINE))
            .bg(rgb(PANEL))
            .on_mouse_down(MouseButton::Left, cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                viewer.press_panel(event, window, cx);
            }))
            .child(
                // The list gives a line no more width than it asks for.
                list(self.work.list.clone(), cx.processor(|viewer, line, window, cx| {
                    viewer.show_thumb(line, window, cx);
                    div().w_full().flex().flex_col().child(viewer.work_line(line, cx)).into_any_element()
                }))
                    .flex_1()
                    .min_h_0()
                    .pb(px(12.)),
            )
            // Painted after the list, so ownership is resolved before the list's bubble listener.
            .child(div().absolute().inset_0().on_scroll(cx.listener(|viewer, event: &gpui::ScrollEvent, window, cx| {
                viewer.scroll_board(event, true, window, cx);
            })))
            .child(canvas(move |_, window, cx| look(&(), window, cx), |_, (), _, _| {}).absolute().size_0())
            .child(edge)
    }

    fn work_line(&self, line: usize, cx: &mut Context<Self>) -> AnyElement {
        let chrome = self.chrome_text();
        match self.work.lines.get(line) {
            None => div().into_any_element(),
            Some(Line::Head(head)) => self.work_head(line, head, cx).into_any_element(),
            Some(Line::Row(row)) => self.work_row(line, row, cx).into_any_element(),
            Some(Line::Problem(problem)) => small(div(), chrome)
                .flex()
                .gap(px(8.))
                .px(px(12.))
                .pt(px(8.))
                .child(icons::FAILED.draw(chrome.px(MARK), ERROR))
                .child(div().min_w_0().text_color(rgb(ERROR)).child(problem.clone()))
                .into_any_element(),
            Some(Line::Part(part)) => self.work_part(line, part, cx).into_any_element(),
            Some(Line::More(count, depth)) => small(div(), chrome)
                .pl(px(12. + INDENT * f32::from(*depth)) + chrome.px(MARK) + px(8.))
                .py(px(4.))
                .child(format!("{count} more"))
                .into_any_element(),
            Some(Line::Rest { key, count, depth }) => {
                let pressed = key.clone();
                small(div(), chrome)
                    .id(("work-rest", line))
                    .mx(px(6.))
                    .pl(px(6. + INDENT * f32::from(*depth)) + chrome.px(MARK) + px(8.))
                    .py(px(4.))
                    .rounded(control())
                    .cursor_pointer()
                    .when(self.work.cursor.as_ref() == Some(key), |row| row.bg(rgb(HIGHLIGHT)))
                    .hover(|row| row.bg(rgb(HIGHLIGHT)))
                    .child(count.map_or_else(|| "Show fewer".to_owned(), |count| format!("{count} more")))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event, window, cx| {
                        if viewer.press_panel(event, window, cx) {
                            viewer.toggle_in(Listed::Unfolded, &pressed, cx);
                        }
                    }))
                    .into_any_element()
            }
            Some(Line::Hidden(sections)) => div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .px(px(12.))
                .pt(px(20.))
                .children(sections.iter().enumerate().map(|(index, (id, title))| {
                    let id = id.clone();
                    small(button(("work-hidden", index), chrome), chrome)
                        .child(icons::PLUS.draw(chrome.px(12.), MUTED))
                        .child(title.clone())
                        .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event, window, cx| {
                            if viewer.press_panel(event, window, cx) {
                                viewer.toggle_in(Listed::Hidden, &id, cx);
                            }
                        }))
                }))
                .into_any_element(),
        }
    }

    fn work_head(&self, line: usize, head: &Head, cx: &Context<Self>) -> Stateful<Div> {
        let chrome = self.chrome_text();
        let focused = self.work.cursor.as_ref() == Some(&head.id);
        let last = !self.work.lines[line + 1..].iter().any(|line| matches!(line, Line::Head(_)));
        let first = !self.work.lines[..line].iter().any(|line| matches!(line, Line::Head(_)));
        let open = |button: MouseButton| {
            let section = head.id.clone();
            (button, cx.listener(move |viewer: &mut Self, event: &MouseDownEvent, window, cx| {
                if viewer.press_panel(event, window, cx) {
                    let rows = viewer.section_rows(&section, first, last);
                    viewer.show_menu(Menu::new(rows, Anchor::Pointer(event.position), Asked::Menu), window, cx);
                }
            }))
        };
        let [(left, open_here), (right, open_there)] = [open(MouseButton::Left), open(MouseButton::Right)];
        let key = head.id.clone();
        let needs = head.id == NEEDS && head.total > 0;
        div()
            .id(("work-head", line))
            .group("work-head")
            .relative()
            .mx(px(6.))
            .mt(px(if first { 6. } else { 14. }))
            .mb(px(2.))
            .px(px(6.))
            .h(chrome.px(26.))
            .rounded(control())
            .flex()
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .text_size(chrome.px(12.))
            .text_color(rgb(if needs { INK } else { MUTED }))
            .when(focused, |row| row.bg(rgb(HIGHLIGHT)))
            .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(head.title.clone()))
            .child(div().flex_none().text_color(rgb(MUTED)).child(head.total.to_string()))
            .children(head.working.filter(|working| *working > 0).map(|working| {
                small(div(), chrome).flex_none().child(format!("{working} working"))
            }))
            .children(head.folded.then(|| icons::RIGHT.draw(chrome.px(14.), MUTED)))
            .children(head.error.as_ref().map(|error| failed(line, error, chrome)))
            .child(
                over(HIGHLIGHT)
                    .right_0()
                    .rounded_r(control())
                    .group_hover("work-head", |tools| tools.visible())
                    .child(icon_button(("work-more", line), icons::MORE, false, 24., chrome).on_mouse_down(left, open_here)),
            )
            .hover(|row| row.bg(rgb(HIGHLIGHT)))
            .on_mouse_down(right, open_there)
            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event, window, cx| {
                if viewer.press_panel(event, window, cx) {
                    viewer.toggle_in(Listed::Folded, &key, cx);
                }
            }))
    }

    fn work_part(&self, line: usize, part: &Part, cx: &Context<Self>) -> Stateful<Div> {
        let chrome = self.chrome_text();
        let key = part.key.clone();
        small(div(), chrome)
            .id(("work-part", line))
            .mx(px(6.))
            .mt(px(4.))
            .pl(px(6. + INDENT * f32::from(part.depth)))
            .pr(px(6.))
            .h(chrome.px(22.))
            .rounded(control())
            .flex()
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .when(self.work.cursor.as_ref() == Some(&part.key), |row| row.bg(rgb(HIGHLIGHT)))
            .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(part.title.clone()))
            .child(div().flex_none().child(part.total.to_string()))
            .children(part.error.as_ref().map(|error| failed(line, error, chrome)))
            .children(part.folded.then(|| icons::RIGHT.draw(chrome.px(14.), MUTED)))
            .hover(|row| row.bg(rgb(HIGHLIGHT)))
            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event, window, cx| {
                if viewer.press_panel(event, window, cx) {
                    viewer.toggle_in(Listed::Folded, &key, cx);
                }
            }))
    }

    /// What the section `id` offers: its place, and those that are hidden.
    fn section_rows(&self, id: &str, first: bool, last: bool) -> Rows {
        let mut rows = Rows::default();
        for (label, icon, up, can) in [("Move Up", icons::UP, true, !first), ("Move Down", icons::DOWN, false, !last)] {
            let id = id.to_owned();
            rows.call(label, move |viewer, _, cx| viewer.move_section(&id, up, cx)).icon(icon).only(can);
        }
        rows.rule();
        let hide = |id: &str| {
            let id = id.to_owned();
            move |viewer: &mut Viewer, _: &mut Window, cx: &mut Context<Viewer>| viewer.toggle_in(Listed::Hidden, &id, cx)
        };
        rows.call("Hide Section", hide(id)).icon(icons::CLOSE);
        let hidden = self.work.lines.iter().find_map(|line| if let Line::Hidden(sections) = line { Some(sections) } else { None });
        for (id, title) in hidden.into_iter().flatten() {
            rows.call(format!("Show {title}"), hide(id)).icon(icons::PLUS);
        }
        rows
    }

    /// What the row `key` offers: what a press on it does, then its buttons.
    fn row_rows(&self, key: &SharedString) -> Rows {
        let mut rows = Rows::default();
        let Some(row) = self.work.row(key) else { return rows };
        let item = &row.item;
        let (label, icon) = match row.spot {
            Spot::Feed if row.open => ("Hide What Is in It", icons::DOWN),
            Spot::Feed if item.folds() => ("Show What Is in It", icons::RIGHT),
            Spot::Feed if item.object.is_none() => ("Open in Browser", icons::EXTERNAL),
            _ => ("Go to Tile", icons::ARROW),
        };
        let go = key.clone();
        rows.call(label, move |viewer, window, cx| {
            viewer.highlight_work(Some(go.clone()));
            viewer.work.button = None;
            viewer.activate_work(window, cx);
        }).icon(icon).only(label != "Open in Browser" || item.url.as_deref().is_some_and(web));
        if item.folds() && row.spot != Spot::Feed {
            let (key, open) = (key.clone(), row.open);
            rows.call(if open { "Hide What Is in It" } else { "Show What Is in It" }, move |viewer, _, cx| {
                viewer.toggle_in(Listed::Unfolded, &key, cx);
            }).icon(if open { icons::DOWN } else { icons::RIGHT });
        }
        rows.rule();
        for button in buttons(row) {
            let key = key.clone();
            let icon = matches!(button, Button::Copy(_)).then_some(icons::COPY);
            let label = button.label();
            let item = rows.call(label, move |viewer, _, cx| viewer.press_work(key.clone(), button.clone(), cx));
            if let Some(icon) = icon {
                item.icon(icon);
            }
        }
        let title = item.title.clone();
        rows.call("Copy Title", move |viewer, _, cx| viewer.press_work(Default::default(), Button::Copy(title.clone()), cx));
        rows
    }

    fn work_row(&self, line: usize, row: &Row, cx: &mut Context<Self>) -> Stateful<Div> {
        let chrome = self.chrome_text();
        let item = &row.item;
        let focused = self.work.cursor.as_ref() == Some(&row.key);
        let typing = focused && self.drawer;
        let ask = match &row.spot {
            Spot::Ask(None) if focused => super::Viewer::open_ask(&self.scene, item.object.as_deref().unwrap_or_default()),
            _ => None,
        };
        let (key, asked) = (row.key.clone(), row.key.clone());
        let frame = div()
            .id(("work-row", line))
            .group("work-row")
            .relative()
            .mx(px(6.))
            .pl(px(6. + INDENT * f32::from(row.depth)))
            .pr(px(6.))
            .rounded(control())
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event, window, cx| {
                viewer.press_row(key.clone(), event, window, cx);
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                if viewer.press_panel(event, window, cx) {
                    let rows = viewer.row_rows(&asked);
                    viewer.show_menu(Menu::new(rows, Anchor::Pointer(event.position), Asked::Menu), window, cx);
                }
            }));
        if let Some(ask) = ask {
            return frame
                .mb(px(2.))
                .p(px(12.))
                .border_1()
                .border_color(rgb(if typing { FOCUS_RING } else { TILE }))
                .bg(rgb(TILE))
                .child(self.question_card(ask, Place::Panel, cx));
        }
        let host = self.live.as_ref().and_then(|live| self.work.hosts.get(live.link()));
        let pending = host.and_then(|host| host.pending.get(&row.key));
        let refused = host.and_then(|host| host.refused.get(&row.key));
        let (state, mark) = if pending.is_some() { (WorkState::Working, INK) } else { (item.state, row.color) };
        let opened = focused && unfolds(item);
        let needs = item.state == WorkState::NeedsYou;
        let quiet = matches!(item.state, WorkState::Done | WorkState::Idle) || pending.is_some();
        let picture = item.image.is_some() || item.video.is_some();
        // What waits for its user, is there to be looked at, explains a failure, or tells of its work has room for
        // it. Any other row is one line, unless that would cut a title inside an open row short.
        let works = item.since.is_some() && matches!(item.state, WorkState::Working | WorkState::Waiting);
        let told = row.open || row.depth == 0 && (works || !item.facts.is_empty());
        let explained = explains_failure(row);
        let long = row.depth > 0 && item.title.chars().count() > LONG;
        let roomy = needs || picture || focused || told || explained || long || refused.is_some();
        let two = roomy && (!row.about.is_empty() || refused.is_some());
        // The time is at the end of the last line, but beside the title of a row that tells more below.
        let below = two && !told && !explained;
        // A press on a button moves no row: what its row waits for shows in the place of the time.
        let end = pending.map_or_else(|| row.time.clone(), |(_, label)| format!("{label}…").into());
        let end = || (!end.is_empty()).then(|| small(div(), chrome).flex_none().child(end.clone()));
        let text = div()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .text_size(chrome.px(13.))
                    .line_height(chrome.px(18.))
                    .text_color(rgb(if quiet { MUTED } else { INK }))
                    .child(
                        div()
                            .min_w_0()
                            .when(needs, |title| title.font_weight(FontWeight::MEDIUM))
                            .map(|title| match (focused || row.open, roomy) {
                                (true, _) => title.flex_1(),
                                (false, true) => title.flex_1().line_clamp(2).text_ellipsis(),
                                (false, false) => title.truncate(),
                            })
                            .child(item.title.clone()),
                    )
                    .when(!roomy, |line| {
                        line.child(
                            div().flex_1().truncate().text_size(chrome.px(12.)).text_color(rgb(MUTED))
                                .when(!row.about.is_empty(), |about| about.min_w(chrome.px(88.)))
                                .child(row.about.clone()),
                        )
                    })
                    .children(item.progress.filter(|progress| progress.total > 0).map(|progress| {
                        let part = (progress.done as f32 / progress.total as f32).clamp(0., 1.);
                        small(div(), chrome).flex().flex_none().items_center().gap(px(6.))
                            .child(div().w(px(32.)).h(px(3.)).rounded_full().bg(rgb(HIGHLIGHT))
                                .child(div().h_full().w(gpui::relative(part)).rounded_full().bg(rgb(MUTED))))
                            .child(format!("{}/{}", progress.done, progress.total))
                    }))
                    .children((!item.items.is_empty()).then(|| {
                        small(div(), chrome).flex_none().line_height(chrome.px(18.)).child(leaves(&item.items).to_string())
                    }))
                    .children((!below).then(end).flatten().map(|end| end.line_height(chrome.px(18.))))
                    .children(item.folds().then(|| {
                        let key = row.key.clone();
                        div().id(("work-fold", line)).flex_none().h(chrome.px(18.)).flex().items_center().ml(px(-4.))
                            .child((if row.open { icons::DOWN } else { icons::RIGHT }).draw(chrome.px(14.), MUTED))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event, window, cx| {
                                if viewer.press_panel(event, window, cx) {
                                    viewer.highlight_work(Some(key.clone()));
                                    viewer.toggle_in(Listed::Unfolded, &key, cx);
                                }
                            }))
                    })),
            )
            .when(two, |text| {
                text.child(
                    small(div(), chrome)
                        .flex()
                        .gap(px(8.))
                        .pt(px(1.))
                        .child(match refused {
                            Some(refused) => div().flex_1().min_w_0().truncate().text_color(rgb(ERROR)).child(refused.clone()),
                            None => div().flex_1().min_w_0()
                                .when(!focused && !row.open, |about| match explained {
                                    true => about.line_clamp(4).text_ellipsis(),
                                    false => about.truncate(),
                                })
                                .when(told && !quiet, |about| about.text_color(rgb(INK)))
                                .child(row.about.clone()),
                        })
                        .children(below.then(end).flatten()),
                )
            })
            .when(told && !item.facts.is_empty(), |text| {
                let began = item.since.filter(|_| row.open).map(|since| match age(since, now()) {
                    now if now == "now" => "just started".to_owned(),
                    age => format!("started {age} ago"),
                });
                let facts: Vec<_> = item.facts.iter().map(|fact| fact.as_ref()).chain(began.as_deref()).collect();
                text.child(small(div(), chrome).pt(px(1.)).when(!row.open, |facts| facts.truncate()).child(facts.join("  ·  ")))
            })
            .children(item.task.iter().chain(item.says()).filter(|_| row.open).map(|text| {
                small(div(), chrome).mt(px(6.)).pl(px(8.)).border_l_2().border_color(rgb(OUTLINE)).child(text.clone())
            }))
            .when(opened, |text| text.children(self.work_details(item, cx)));
        // Buttons that wait for one of them keep their place, so that no other row moves under the pointer.
        let buttons = (focused || pending.is_none()).then(|| {
            buttons(row).enumerate().map(|(index, press)| {
                let key = row.key.clone();
                small(button(("work-button", line * 8 + index), chrome), chrome)
                    .when(pending.is_none(), |button| button.text_color(rgb(INK)))
                    .when(typing && self.work.button.as_ref().is_some_and(|(at, _)| *at == index), |button| {
                        button.border_color(rgb(FOCUS_RING))
                    })
                    .child(press.label())
                    .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event, window, cx| {
                        if viewer.press_panel(event, window, cx) {
                            viewer.press_work(key.clone(), press.clone(), cx);
                        }
                    }))
            }).collect::<Vec<_>>()
        }).filter(|buttons| !buttons.is_empty());
        let ground = if typing { HIGHLIGHT } else if focused || needs { TILE } else { PANEL };
        // The highlighted row shows its picture whole, below its text.
        let thumb = self.picture(item, true);
        let shows = item.video.is_some() || item.image.is_some() && !thumb.is_some_and(|thumb| matches!(thumb.image, Some(None)));
        let thumb = (shows && !focused).then(|| {
            div().flex_none().w(chrome.px(THUMB[0])).h(chrome.px(THUMB[1])).relative().rounded(px(4.)).overflow_hidden().bg(rgb(RAISED))
                .border_1().border_color(rgb(HAIRLINE))
                .children(image_of(thumb, gpui::ObjectFit::Cover))
                .when(item.video.is_some(), |thumb| thumb.child(play(chrome, 20.)))
        });
        frame
            .flex()
            .gap(px(8.))
            .mb(px(if roomy { 2. } else { 0. }))
            .when(row.depth == 0 && self.work.lines[..line].last().is_some_and(Line::inside), |row| row.mt(px(10.)))
            .py(px(if needs { 8. } else if roomy && row.depth == 0 { 6. } else { 4. }))
            .when(ground != PANEL, |row| row.bg(rgb(ground)))
            .hover(|row| row.bg(rgb(HIGHLIGHT)))
            .map(|row| match thumb {
                Some(thumb) => row.child(thumb),
                None => row.child(div().h(chrome.px(18.)).flex().items_center().child(icon(state).draw(chrome.px(MARK), mark))),
            })
            .map(|row| match buttons {
                None => row.child(text),
                // The highlighted row shows all of its text, which buttons over it would hide.
                Some(buttons) if focused => {
                    row.child(text.child(div().pt(px(6.)).pb(px(2.)).flex().flex_wrap().gap(px(4.)).children(buttons)))
                }
                Some(buttons) => row.child(text).child(
                    over(HIGHLIGHT).group_hover("work-row", |tools| tools.visible()).children(buttons),
                ),
            })
    }

    /// The steps and the picture of a row, below its lines.
    fn work_details(&self, item: &WorkItem, cx: &Context<Self>) -> Vec<AnyElement> {
        let chrome = self.chrome_text();
        let mut parts = Vec::new();
        if !item.steps.is_empty() {
            parts.push(
                div().pt(px(6.)).flex().flex_col().gap(px(3.)).text_size(chrome.px(12.)).line_height(chrome.px(17.))
                    .children(item.steps.iter().enumerate().map(|(index, step)| {
                        div().flex().gap(px(6.))
                            .child(div().flex_none().w(chrome.px(16.)).text_right().text_color(rgb(MUTED)).child((index + 1).to_string()))
                            .child(div().min_w_0().flex_1().child(step.clone()))
                    }))
                    .into_any_element(),
            );
        }
        let picture = self.picture(item, false);
        // Its place is kept while it is read. One that is not there leaves it.
        let shows = item.image.is_some() && !picture.is_some_and(|picture| matches!(picture.image, Some(None)));
        if let Some(path) = item.video.as_ref().or(item.image.as_ref().filter(|_| shows)).cloned() {
            let open = cx.listener(move |viewer: &mut Self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>| {
                if viewer.press_panel(event, window, cx) {
                    // The board takes no edit while the panel has the keys.
                    viewer.set_drawer(false);
                    viewer.open_media(&path, None, window, cx);
                }
            });
            let shown = if shows {
                // Its thumb stands in for it until it is read.
                let thumb = image_of(self.picture(item, true), gpui::ObjectFit::Contain);
                div().h(chrome.px(PICTURE_HEIGHT)).children(image_of(picture, gpui::ObjectFit::Contain).or(thumb))
            } else {
                div().h(chrome.px(40.))
            };
            parts.push(
                shown.mt(px(8.)).relative().w_full().rounded(px(4.)).bg(rgb(PANEL)).overflow_hidden()
                    .when(item.video.is_some(), |shown| shown.child(play(chrome, 32.)))
                    .on_mouse_down(MouseButton::Left, open)
                    .into_any_element(),
            );
        }
        parts
    }

    /// What has been read of `item`'s picture. A path that is not whole counts from the folder of the board shown.
    fn picture(&self, item: &WorkItem, thumb: bool) -> Option<&Picture> {
        let path = resolved(item.image.as_ref()?, &self.scene.as_ref()?.root);
        let link = self.live.as_ref()?.link();
        self.work.pictures.iter().find(|picture| picture.thumb == thumb && picture.path == *path && picture.link == *link)
    }

    /// Reads the picture of the highlighted row, if it has one that is not there yet.
    fn show_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.work.cursor.as_deref().and_then(|key| self.work.row(key));
        if let Some(item) = row.map(|row| row.item.clone()) {
            self.read_picture(&item, false, window, cx);
        }
    }

    /// Reads the thumb of a line that shows. Whichever finds others being read asks again once one of them is there,
    /// as that draws the panel.
    fn show_thumb(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Line::Row(row)) = self.work.lines.get(line)
            && row.item.image.is_some()
            && self.work.pictures.iter().filter(|picture| picture.thumb && picture.image.is_none()).count() < READS
        {
            let item = row.item.clone();
            self.read_picture(&item, true, window, cx);
        }
    }

    fn read_picture(&mut self, item: &WorkItem, thumb: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(live), Some(scene), Some(path)) = (&self.live, &self.scene, &item.image) else { return };
        if self.picture(item, thumb).is_some() {
            return;
        }
        let (path, link) = (SharedString::from(resolved(path, &scene.root).into_owned()), live.link().clone());
        let kept = self.work.pictures.iter().filter(|picture| picture.thumb == thumb).count();
        if kept == if thumb { THUMBS } else { PICTURES }
            && let Some(oldest) = self.work.pictures.iter().position(|picture| picture.thumb == thumb)
            && let Some(image) = self.work.pictures.remove(oldest).image.flatten()
        {
            let _ = window.drop_image(image);
        }
        // A thumb fills its place, so its longer side can reach past it.
        let [w, h] = if thumb { THUMB.map(|side| f64::from(side) * 1.5) } else { [self.work.prefs.width, PICTURE_HEIGHT].map(f64::from) };
        // It can be anywhere on the host, not only in the board's folder.
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder).to_owned() + "/";
        let (tier, svg) = (image_tiles::tier(Frame { x: 0., y: 0., w, h }, window.scale_factor()), cx.svg_renderer());
        let (canceled, cancel) = channel::bounded::<()>(1);
        let read = cx.background_executor().spawn({
            let (link, path) = (link.clone(), path.clone());
            async move {
                image_original(&link, &folder, &path, tier, &svg, async { canceled.closed().await }).await.ok().flatten()
            }
        });
        self.work.pictures.push(Picture { link: link.clone(), path: path.clone(), thumb, image: None, _cancel: cancel });
        cx.spawn(async move |this, cx| {
            let image = read.await.map(|preview| preview.image);
            let _ = this.update(cx, |viewer, cx| {
                let read = |picture: &&mut Picture| picture.thumb == thumb && picture.path == path && picture.link == link;
                if let Some(picture) = viewer.work.pictures.iter_mut().find(read) {
                    picture.image = Some(image);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Before anything sees a press: one on the board takes the keys from the panel, and one in the
    /// panel puts them there.
    pub(super) fn turn_to_panel(&mut self, event: &MouseDownEvent, window: &Window) {
        if !self.work.open || self.dialogs().into_iter().any(|open| open) {
            return;
        }
        let (at, board) = (xy(event.position), self.viewport(window));
        if board.contains(at) {
            if self.drawer {
                self.set_drawer(false);
            }
        } else if at[1] < board.h && (at[0] < board.x - EDGE || at[0] > board.x + board.w + EDGE) {
            self.drawer = true;
        }
    }

    /// Whether `at` is over the panel, whose list scrolls by itself.
    pub(super) fn over_panel(&self, at: [f64; 2], window: &Window) -> bool {
        let board = self.viewport(window);
        self.work.open && at[1] < board.h && !(board.x..board.x + board.w).contains(&at[0])
    }
}

/// Why the rows of the section at `line` are old, and how old they are.
fn failed(line: usize, (error, since): &(SharedString, SharedString), chrome: ChromeTextSize) -> Stateful<Div> {
    let error = error.clone();
    small(div(), chrome)
        .id(("work-error", line))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.))
        .text_color(rgb(ERROR))
        .child(icons::FAILED.draw(chrome.px(12.), ERROR))
        .child(since.clone())
        .tooltip(move |_, cx| cx.new(|_| Tip(error.clone(), chrome.px(12.))).into())
}

fn image_of(picture: Option<&Picture>, fit: gpui::ObjectFit) -> Option<AnyElement> {
    let image = picture?.image.as_ref()?.clone()?;
    Some(gpui::img(gpui::ImageSource::Render(image)).size_full().object_fit(fit).into_any_element())
}

/// Says over a picture that it is of a video.
fn play(chrome: ChromeTextSize, side: f32) -> Div {
    div().absolute().inset_0().flex().items_center().justify_center().child(
        div().size(chrome.px(side)).rounded_full().bg(rgb(FLOATING)).flex().items_center().justify_center()
            .child(icons::PLAY.draw(chrome.px(side * 0.6), INK)),
    )
}

fn small<T: Styled>(item: T, chrome: ChromeTextSize) -> T {
    item.text_size(chrome.px(11.)).line_height(chrome.px(15.)).text_color(rgb(MUTED))
}

fn button(id: (&'static str, usize), chrome: ChromeTextSize) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .h(chrome.px(22.))
        .px(px(8.))
        .rounded(px(4.))
        .border_1()
        .border_color(rgb(RAISED))
        .bg(rgb(RAISED))
        .cursor_pointer()
        .hover(|button| button.border_color(rgb(OUTLINE)))
}

/// Buttons over the right end of a row, which keeps its layout.
fn over(ground: u32) -> Div {
    div()
        .invisible()
        .absolute()
        .top_0()
        .bottom_0()
        .right(px(6.))
        .flex()
        .items_center()
        .gap(px(4.))
        .pl(px(10.))
        .bg(rgb(ground))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, state: WorkState) -> WorkItem {
        WorkItem { id: id.to_owned().into(), title: id.to_owned().into(), state, ..WorkItem::default() }
    }

    fn on(object: &str, item: WorkItem) -> WorkItem {
        WorkItem { object: Some(object.to_owned().into()), ..item }
    }

    fn section(id: &str, items: Vec<WorkItem>) -> WorkSection {
        let items: Vec<_> = items.into_iter().map(Arc::new).collect();
        WorkSection { id: id.to_owned().into(), title: id.to_owned().into(), total: leaves(&items), as_of: None, error: None, items }
    }

    fn host(sections: Vec<WorkSection>) -> HostWork {
        let feed = Feed { run: ["feed".to_owned()].into(), sections, error: None, read: None };
        HostWork { feeds: vec![feed], ..HostWork::default() }
    }

    fn shown(agents: &[Arc<WorkItem>]) -> [Board<'_>; 1] {
        [Board { key: None, title: "", items: &[], agents }]
    }

    /// The panel's lines: a section as `id total`, a folded one in brackets, and a row as its ID.
    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|line| match line {
            Line::Problem(problem) => format!("! {problem}"),
            Line::Head(head) if head.folded => format!("[{} {}]", head.id, head.total),
            Line::Head(head) => format!("{} {}", head.id, head.total),
            Line::Row(row) => format!("{}{}", " ".repeat(1 + usize::from(row.depth)), row.item.id),
            Line::Part(part) if part.folded => format!("{}[{} {}]", " ".repeat(1 + usize::from(part.depth)), part.title, part.total),
            Line::Part(part) => format!("{}{} {}", " ".repeat(1 + usize::from(part.depth)), part.title, part.total),
            Line::More(count, depth) => format!("{}+{count}", " ".repeat(1 + usize::from(*depth))),
            Line::Rest { count, depth, .. } => format!("{}more {count:?}", " ".repeat(1 + usize::from(*depth))),
            Line::Hidden(sections) => format!("hidden {}", sections.len()),
        }).collect()
    }

    #[test]
    fn a_feed_row_for_a_live_agent_is_that_agents_row_and_keeps_its_state() {
        let agents = [Arc::new(on("obj_a", item("obj_a", WorkState::Working))), Arc::new(on("obj_b", item("obj_b", WorkState::Idle)))];
        let told = |state| WorkItem { detail: Some("Compares two plans".into()), ..on("obj_a", item("owner:a", state)) };
        let work = host(vec![
            section("agents", vec![told(WorkState::Failed), item("owner:c", WorkState::Failed)]),
            // The board sees it work, so it waits for no one.
            section("needs_you", vec![told(WorkState::NeedsYou), on("obj_done", item("ask", WorkState::NeedsYou)), item("todo", WorkState::NeedsYou)]),
        ]);
        let built = build(&shown(&agents), &work, &WorkPanel::default(), 0, |object| object == "obj_done");
        assert_eq!(text(&built.lines), ["needs_you 1", " todo", "agents 3", " owner:c", " obj_a", " obj_b"]);
        assert_eq!(built.needs, 1);
        let Line::Row(row) = &built.lines[4] else { panic!() };
        assert_eq!((row.item.state, row.about.as_ref()), (WorkState::Working, "Compares two plans"));
    }

    #[test]
    fn agents_go_by_who_waits_longest_and_idle_ones_come_last() {
        let agent = |id: &str, state, at| Arc::new(WorkItem { at: Some(at), ..on(id, item(id, state)) });
        let agents = [
            agent("idle", WorkState::Idle, 10), agent("works", WorkState::Working, 5), agent("asked", WorkState::NeedsYou, 90),
            agent("asked first", WorkState::NeedsYou, 30), agent("done", WorkState::Done, 1),
        ];
        let built = build(&shown(&agents), &HostWork::default(), &WorkPanel::default(), 100, |_| false);
        assert_eq!(text(&built.lines)[2..], [" asked first", " asked", " works", " done", " idle"]);
    }

    #[test]
    fn sections_keep_the_users_order_folds_and_hidden_ones() {
        let group = WorkItem {
            items: vec![Arc::new(item("one", WorkState::Ready)), Arc::new(item("two", WorkState::Ready))],
            ..item("repo", WorkState::Ready)
        };
        let mut prs = section("prs", vec![group]);
        prs.total = 9;
        let mut work = host(vec![prs, section("tickets", vec![item("t", WorkState::Idle)]), section("slack", Vec::new())]);
        work.feeds.push(Feed {
            run: ["later".to_owned()].into(), sections: vec![section("tickets", vec![item("u", WorkState::Idle)])], error: None, read: None,
        });
        work.feeds.push(Feed { run: ["broken".to_owned()].into(), sections: Vec::new(), error: Some("broken: not found".into()), read: None });
        let list = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        let mut prefs = WorkPanel { order: list(&["tickets", "prs"]), hidden: list(&["slack"]), folded: list(&["agents"]), ..WorkPanel::default() };
        let lines = |prefs: &WorkPanel| text(&build(&[], &work, prefs, 0, |_| false).lines);
        assert_eq!(lines(&prefs), ["! broken: not found", "tickets 1", " u", "prs 9", " repo", " +7", "needs_you 0", "[agents 0]", "hidden 1"]);
        prefs.unfolded = list(&["prs/repo"]);
        assert_eq!(lines(&prefs)[3..8], ["prs 9", " repo", "  one", "  two", " +7"]);
    }

    #[test]
    fn an_open_agent_lists_what_it_is_made_of_and_keeps_its_place_while_it_works() {
        let agent = |id: &str, since, at| WorkItem {
            since: Some(since),
            at: Some(at),
            facts: vec!["2 subagents".into()],
            sections: vec![
                WorkSection { total: 5, ..section("tasks", vec![item("now", WorkState::Working), WorkItem {
                    items: vec![Arc::new(item("old", WorkState::Done)), Arc::new(item("older", WorkState::Done))],
                    ..item("done", WorkState::Done)
                }]) },
                section("subagents", vec![item("one", WorkState::Working)]),
            ],
            ..item(id, WorkState::Working)
        };
        let work = |first, second| {
            host(vec![section("agents", vec![agent("a", 10, first), agent("b", 20, second), item("c", WorkState::Done)])])
        };
        let list = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        let mut prefs = WorkPanel { hidden: list(&["needs_you"]), ..WorkPanel::default() };
        let lines = |work: &HostWork, prefs: &WorkPanel| text(&build(&[], work, prefs, 100, |_| false).lines);
        for (first, second) in [(90, 80), (80, 90)] {
            assert_eq!(lines(&work(first, second), &prefs), ["agents 3", " a", " b", " c", "hidden 1"]);
        }
        let work = work(90, 80);
        let Line::Head(head) = &build(&[], &work, &prefs, 100, |_| false).lines[0] else { panic!() };
        assert_eq!(head.working, Some(2));
        prefs.unfolded = list(&["agents/a", "agents/a/tasks/done"]);
        prefs.folded = list(&["agents/a/subagents"]);
        assert_eq!(
            lines(&work, &prefs),
            ["agents 3", " a", "  tasks 5", "  now", "  done", "   old", "   older", "  +2", "  [subagents 1]", " b", " c", "hidden 1"]
        );
    }

    #[test]
    fn a_long_list_inside_an_open_row_shows_its_first_rows_until_the_rest_is_asked_for() {
        let list = |count: usize| (0..count).map(|id| item(&id.to_string(), WorkState::Waiting)).collect::<Vec<_>>();
        let lines = |count, open: &[&str]| {
            let agent = WorkItem { sections: vec![section("tasks", list(count))], ..item("a", WorkState::Working) };
            let unfolded = ["agents/a"].iter().chain(open).map(|key| (*key).to_owned()).collect();
            let prefs = WorkPanel { hidden: vec![NEEDS.to_owned()], unfolded, ..WorkPanel::default() };
            text(&build(&[], &host(vec![section("agents", vec![agent])]), &prefs, 0, |_| false).lines)[2..].to_vec()
        };
        // One row alone is not worth a line that says so.
        assert_eq!(lines(6, &[]), ["  tasks 6", "  0", "  1", "  2", "  3", "  4", "  5", "hidden 1"]);
        assert_eq!(lines(9, &[]), ["  tasks 9", "  0", "  1", "  2", "  3", "  4", "  more Some(4)", "hidden 1"]);
        assert_eq!(lines(9, &["agents/a/tasks\u{1f}rest"])[9..], ["  8", "  more None", "hidden 1"]);
    }

    fn offers(id: &str, label: &str) -> WorkItem {
        let action = easl_desktop::WorkAction { label: label.to_owned().into(), command: [label.to_owned()].into() };
        WorkItem { actions: vec![action], ..item(id, WorkState::Ready) }
    }

    /// The rows of a feed's section, by key, with the first button of each.
    fn pressable(work: &Work) -> Vec<(SharedString, Button)> {
        let rows = work.lines.iter().filter_map(|line| if let Line::Row(row) = line { Some(row) } else { None });
        rows.map(|row| (row.key.clone(), buttons(row).next().unwrap())).collect()
    }

    fn lines_of(items: Vec<WorkItem>) -> Vec<Line> {
        build(&[], &host(vec![section("s", items)]), &WorkPanel::default(), 0, |_| false).lines
    }

    #[test]
    fn a_button_runs_what_it_said_and_only_its_own_row_waits_for_it() {
        let (acts, sent) = channel::unbounded();
        let [link, other] = ["one", "two"].map(|host| Link::Relay(easl_desktop::Relay::command(host).unwrap()));
        let running = |link: &Link| Some(Running { link: link.clone(), acts: acts.clone(), ended: channel::bounded(1).1 });
        let mut work = Work { running: running(&link), ..Work::default() };
        let press_on = |link: &Link, work: &mut Work, (key, button): (SharedString, Button)| {
            let Button::Act { label, command, feed } = button else { panic!("{button:?}") };
            work.act(link, key, label, command, feed);
            sent.try_recv().map(|act| (act.ticket, act.command.join(" ")))
        };
        let press = |work: &mut Work, on| press_on(&link, work, on);
        // The feed has one ID on two rows.
        work.install(lines_of(vec![offers("x", "Deploy"), offers("x", "Rollback")]));
        let [deploy, rollback] = <[_; 2]>::try_from(pressable(&work)).unwrap();
        // It prints something else between the draw and the press.
        work.install(lines_of(vec![offers("x", "Erase"), offers("x", "Deploy")]));
        let (first, command) = press(&mut work, rollback.clone()).unwrap();
        assert_eq!(command, "Rollback");
        assert!(press(&mut work, rollback.clone()).is_err(), "its row waits for the first press");
        let (second, command) = press(&mut work, deploy.clone()).unwrap();
        assert_eq!(command, "Deploy");
        let host = work.hosts.get_mut(&link).unwrap();
        assert!(host.acted(first, Err("no".into())));
        assert_eq!((host.pending.get(&deploy.0).map(|(ticket, _)| *ticket), host.pending.len()), (Some(second), 1));
        assert!(host.refused.contains_key(&rollback.0) && !host.refused.contains_key(&deploy.0));

        // Another host has a row of the same name, and the first one's action still runs.
        work.running = running(&other);
        let (third, _) = press_on(&other, &mut work, deploy.clone()).unwrap();
        work.running = running(&link);
        assert!(press(&mut work, deploy.clone()).is_err(), "it runs twice");
        assert!(!work.hosts.get_mut(&other).unwrap().acted(second, Err("late".into())));
        assert_eq!(work.hosts[&other].pending[&deploy.0].0, third);
        assert!(work.hosts[&other].refused.is_empty() && work.hosts.get_mut(&link).unwrap().acted(second, Ok(())));
        assert!(press(&mut work, deploy).is_ok(), "the row is stuck");
    }

    #[test]
    fn what_a_replaced_follower_read_does_not_cover_what_the_new_one_read() {
        let link = Link::Relay(easl_desktop::Relay::command("one").unwrap());
        let mut work = Work::default();
        let start = |work: &mut Work| {
            let ended = channel::bounded(1).1;
            work.running = Some(Running { link: link.clone(), acts: channel::unbounded().0, ended: ended.clone() });
            ended
        };
        let old = start(&mut work);
        assert!(work.take(&link, &old, WorkUpdate::Feeds(Err("old".into()))));
        work.hosts.get_mut(&link).unwrap().pending.insert("row".into(), (7, "Deploy".into()));
        let new = start(&mut work);
        assert!(work.take(&link, &new, WorkUpdate::Feeds(Err("new".into()))));
        assert!(!work.take(&link, &old, WorkUpdate::Feeds(Err("late".into()))));
        assert_eq!(work.hosts[&link].problem.as_deref(), Some("new"));
        assert!(work.take(&link, &old, WorkUpdate::Acted { ticket: 7, outcome: Ok(()) }));
        assert!(work.hosts[&link].pending.is_empty(), "the row is stuck");
    }

    #[test]
    fn a_row_waits_for_a_reading_after_the_action_when_another_follower_ran_it() {
        let link = Link::Relay(easl_desktop::Relay::command("one").unwrap());
        let (acts, sent) = channel::unbounded();
        let start = |work: &mut Work| {
            let ended = channel::bounded(1).1;
            work.running = Some(Running { link: link.clone(), acts: acts.clone(), ended: ended.clone() });
            ended
        };
        let mut work = Work::default();
        work.install(lines_of(vec![offers("x", "Deploy")]));
        let [(key, Button::Act { label, command, feed })] = <[_; 1]>::try_from(pressable(&work)).unwrap() else { panic!() };
        let old = start(&mut work);
        work.act(&link, key.clone(), label, command, feed.clone());
        let ticket = sent.try_recv().unwrap().ticket;
        let new = start(&mut work);
        assert!(!work.take(&link, &old, WorkUpdate::Acted { ticket, outcome: Ok(()) }));
        let again = sent.try_recv().unwrap();
        assert_eq!((again.ticket, again.feed, again.command.len()), (ticket, feed, 0));
        assert!(work.hosts[&link].pending.contains_key(&key), "the row offers it again");
        assert!(work.take(&link, &new, WorkUpdate::Acted { ticket, outcome: Ok(()) }));
        assert!(work.hosts[&link].pending.is_empty(), "the row is stuck");
    }

    #[test]
    fn the_keys_do_not_move_to_a_button_that_takes_anothers_place() {
        let mut work = Work::default();
        work.install(lines_of(vec![offers("x", "Deploy")]));
        let [(key, deploy)] = <[_; 1]>::try_from(pressable(&work)).unwrap();
        (work.cursor, work.button) = (Some(key), Some((0, deploy)));
        work.install(lines_of(vec![offers("new", "Erase"), offers("x", "Deploy")]));
        assert!(work.button.is_some());
        work.install(lines_of(vec![offers("x", "Rollback")]));
        assert_eq!(work.button, None);
    }

    #[test]
    fn times_change_with_the_minute_and_say_what_is_still_to_come() {
        let at = 1_000 * 60 + 59;
        assert_eq!(age(at, at), "now");
        assert_eq!(age(at, at + 1), "1m");
        assert_eq!(age(at, at + 3 * 3600), "3h");
        assert_eq!(age(at, at + 15 * 24 * 3600), "2w");
        assert_eq!(age(at + 2 * 24 * 3600, at), "in 2d");
    }

    #[cfg(target_os = "linux")]
    fn wheel_across_work_and_tile_bar(start_on_bar: bool) {
        use super::super::tests::{dispatch, draw, tile_bar_middle, with_keyboard_board};
        use gpui::{PlatformInput, ScrollDelta, ScrollEvent, point};

        let tiles = (0..3).map(|ix| json!({
            "id": format!("obj_tile_{ix}"), "type": "note", "rev": 1, "z": 0,
            "frame": {"x": ix * 700, "y": 0, "w": 300, "h": 400}, "props": {},
        }));
        let asks = (0..60).map(|ix| json!({
            "id": format!("obj_ask_{ix}"), "type": "question", "rev": 1, "z": 0,
            "frame": {"x": 0, "y": 0, "w": 0, "h": 0},
            "props": {"question": format!("Question {ix}?"), "options": [{"id": "yes", "label": "Yes"}]},
        }));
        with_keyboard_board(tiles.chain(asks).collect(), move |cx, handle| {
            handle.update(cx, |viewer, _, _| viewer.work.open = true).unwrap();
            draw(cx, handle);
            let (bar, panel) = handle.update(cx, |viewer, window, _| {
                let panel = viewer.work.list.viewport_bounds().center();
                assert!(viewer.over_panel(xy(panel), window));
                (tile_bar_middle(viewer, window), panel)
            }).unwrap();
            let selection = |cx: &mut gpui::App| handle.update(cx, |viewer, _, _| {
                viewer.selection.single().map(str::to_owned)
            }).unwrap();
            let top = |cx: &mut gpui::App| handle.update(cx, |viewer, _, _| viewer.work.list.logical_scroll_top()).unwrap();
            let wheel = |cx: &mut gpui::App, position| dispatch(cx, handle, PlatformInput::Scroll(ScrollEvent {
                position, delta: ScrollDelta::Lines(point(0., -3.)), ..Default::default()
            }));
            let initial = top(cx);
            if start_on_bar {
                wheel(cx, bar);
                assert_eq!(selection(cx).as_deref(), Some("obj_tile_0"));
                wheel(cx, panel);
                assert_eq!(top(cx), initial, "the Work list took a tile-bar wheel event");
                assert_eq!(selection(cx).as_deref(), Some("obj_tile_1"));
            } else {
                let board = point(bar.x, px(150.));
                let offset = |cx: &mut gpui::App| handle.update(cx, |viewer, _, _| viewer.camera.offset).unwrap();
                let before = offset(cx);
                wheel(cx, panel);
                assert_ne!(top(cx), initial, "the fixture's Work list did not scroll");
                wheel(cx, bar);
                assert_eq!(selection(cx), None, "the tile bar took a Work-list wheel event");
                wheel(cx, board);
                assert_eq!(offset(cx), before, "the canvas took a Work-list wheel event");

                draw(cx, handle);
                let touch = |cx: &mut gpui::App, position, touch_phase| dispatch(cx, handle, PlatformInput::Scroll(ScrollEvent {
                    position, touch_phase, source: gpui::ScrollSource::Touch,
                    delta: ScrollDelta::Pixels(point(px(0.), px(-40.))), ..Default::default()
                }));
                let list_top = top(cx);
                touch(cx, board, gpui::TouchPhase::Started);
                let panned = offset(cx);
                assert_eq!(panned, [before[0], before[1] - 40.]);
                touch(cx, panel, gpui::TouchPhase::Moved);
                assert_eq!(offset(cx), [panned[0], panned[1] - 40.], "Work interrupted a canvas pan");
                assert_eq!(top(cx), list_top, "a canvas pan moved the Work list");
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_work_list_does_not_take_a_tile_bar_wheel() {
        use super::super::tests::with_tile_bar;

        if with_tile_bar("viewer::work_panel::tests::the_work_list_does_not_take_a_tile_bar_wheel") {
            wheel_across_work_and_tile_bar(true);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_tile_bar_does_not_take_a_work_list_wheel() {
        use super::super::tests::with_tile_bar;

        if with_tile_bar("viewer::work_panel::tests::the_tile_bar_does_not_take_a_work_list_wheel") {
            wheel_across_work_and_tile_bar(false);
        }
    }

    #[test]
    fn new_rows_do_not_move_what_the_list_shows() {
        let mut work = Work::default();
        let lines = |ids: &[&str]| {
            let work = host(vec![section("s", ids.iter().map(|id| item(id, WorkState::Idle)).collect())]);
            build(&[], &work, &WorkPanel::default(), 0, |_| false).lines
        };
        work.install(lines(&["a", "b", "c", "d"]));
        // The two built-in sections and the feed's own come first.
        work.list.scroll_to(gpui::ListOffset { item_ix: 5, offset_in_item: px(3.) });
        work.install(lines(&["new", "a", "b", "c", "d"]));
        assert_eq!((work.list.item_count(), work.list.logical_scroll_top().item_ix), (8, 6));
    }

    fn question_scene(objects: serde_json::Value) -> Scene {
        let snapshot = json!({
            "board": "brd_work", "root": "/work", "revision": 1, "objects": objects,
        });
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    #[test]
    fn post_answer_prefers_remaining_ask_then_actionable_review_then_finished_work() {
        let other_scene = question_scene(json!([{
            "id": "obj_other_ask", "type": "question", "z": 1, "rev": 1,
            "frame": {"x": 0, "y": 0, "w": 300, "h": 200},
            "props": {"question": "Next ask?", "status": "open", "options": [{"id": "yes", "label": "Yes"}]},
        }]));
        let other_items = super::super::attention::items(&other_scene);
        let other_key = BoardKey::new(Link::Relay(easl_desktop::Relay::command("other").unwrap()), "brd_other".into());
        let done_agent = Arc::new(on("obj_done", item("done_agent", WorkState::Done)));
        let working_agent = Arc::new(on("obj_work", item("working_agent", WorkState::Working)));
        let idle_agent = Arc::new(on("obj_idle", item("idle_agent", WorkState::Idle)));
        let agents = [working_agent, done_agent, idle_agent];
        let mut review = section("review", vec![
            // Passive rows without any action, media, link, or live tile are skipped.
            item("passive", WorkState::Ready),
            WorkItem { url: Some("javascript:alert(1)".into()), ..item("bad_url", WorkState::Ready) },
            on("obj_missing", item("missing_tile", WorkState::Ready)),
            WorkItem { image: Some("shots/chart.png".into()), ..item("card:chart", WorkState::Ready) },
            offers("card:seen", "Seen"),
        ]);
        review.title = "To look at".into();
        let work = host(vec![
            section(NEEDS, vec![offers("todo:key", "Done")]),
            review,
        ]);

        // An open ask on another open board still comes before To look at or finished work.
        let with_other_ask = [
            Board { key: None, title: "", items: &[], agents: &agents },
            Board { key: Some(&other_key), title: "Other", items: &other_items, agents: &[] },
        ];
        let built = build(&with_other_ask, &work, &WorkPanel::default(), 0, |_| false);
        assert_eq!(post_answer_target(&built.lines, |_| false).as_deref(), Some("needs_you/obj_other_ask"));

        // Once the final ask is gone, focus the first actionable To look at row (beating agents above it).
        let built = build(&shown(&agents), &work, &WorkPanel::default(), 0, |_| false);
        assert_eq!(post_answer_target(&built.lines, |_| false).as_deref(), Some("review/card:chart"));

        // If a review row points at an open board tile, that row is actionable too.
        assert_eq!(post_answer_target(&built.lines, |id| id == "obj_missing").as_deref(), Some("review/missing_tile"));

        // Without To look at rows, focus the first actionable finished agent (skipping Working/Idle and Needs you).
        let no_review = host(vec![section(NEEDS, vec![offers("todo:key", "Done")])]);
        let built = build(&shown(&agents), &no_review, &WorkPanel::default(), 0, |_| false);
        assert_eq!(post_answer_target(&built.lines, |_| false).as_deref(), Some("agents/done_agent"));

        // A folded To look at section is focused only when no visible actionable finished work exists.
        let only_working = [Arc::new(on("obj_work", item("working_agent", WorkState::Working)))];
        let folded = WorkPanel { folded: vec![REVIEW.to_owned()], ..WorkPanel::default() };
        let built = build(&shown(&only_working), &work, &folded, 0, |_| false);
        assert_eq!(post_answer_target(&built.lines, |_| false).as_deref(), Some("review"));

        // A hidden To look at section with no finished work leaves no jump target.
        let hidden = WorkPanel { hidden: vec![REVIEW.to_owned()], ..WorkPanel::default() };
        let built = build(&shown(&only_working), &work, &hidden, 0, |_| false);
        assert_eq!(post_answer_target(&built.lines, |_| false), None);
    }

    #[test]
    fn follow_ask_records_left_ask_only_after_panel_answer_engagement() {
        let mut work = Work::default();

        // Ordinary focus without answering never arms post-answer handoff.
        work.follow_ask(Some("obj_ask"));
        assert!(!work.answer_engaged.get());
        work.follow_ask(None);
        assert_eq!(work.answered_ask, None);

        // Interacting/submitting on the ask arms handoff when the final ask leaves.
        work.follow_ask(Some("obj_ask"));
        work.reveal();
        assert!(work.answer_engaged.get());
        work.follow_ask(None);
        assert_eq!(work.answered_ask.as_deref(), Some("obj_ask"));
        assert!(!work.answer_engaged.get());

        // Advancing directly to another open ask on the shown board clears handoff state.
        work.follow_ask(Some("obj_first"));
        work.reveal();
        work.follow_ask(Some("obj_second"));
        assert_eq!(work.cursor.as_deref(), Some("needs_you/obj_second"));
        assert_eq!(work.answered_ask, None);
        assert!(!work.answer_engaged.get());

        // Moving focus to another row cancels panel-answer engagement.
        work.follow_ask(Some("obj_ask"));
        work.reveal();
        work.highlight(Some("agents/obj_done".into()));
        assert!(!work.answer_engaged.get());
        assert_eq!(work.answered_ask, None);
    }

    #[test]
    fn ask_answered_distinguishes_answered_from_cancelled_and_open() {
        let scene = question_scene(json!([
            {
                "id": "obj_answered", "type": "question", "z": 1, "rev": 2,
                "frame": {"x": 0, "y": 0, "w": 300, "h": 200},
                "props": {"question": "Done?", "status": "answered", "answer": {"note": "yes"}},
            },
            {
                "id": "obj_cancelled", "type": "question", "z": 2, "rev": 2,
                "frame": {"x": 0, "y": 240, "w": 300, "h": 200},
                "props": {"question": "Cancelled?", "status": "cancelled"},
            },
            {
                "id": "obj_open", "type": "question", "z": 3, "rev": 1,
                "frame": {"x": 0, "y": 480, "w": 300, "h": 200},
                "props": {"question": "Open?", "status": "open"},
            },
        ]));
        assert!(Viewer::ask_answered(&scene, "obj_answered"));
        assert!(!Viewer::ask_answered(&scene, "obj_cancelled"));
        assert!(!Viewer::ask_answered(&scene, "obj_open"));
        assert!(!Viewer::ask_answered(&scene, "obj_missing"));
    }

    #[test]
    fn explains_failure_gives_room_to_corrections_without_widening_compact_tickets() {
        let correction = WorkItem {
            status: Some("not so".into()),
            detail: Some("The linked page showed the Dec 30 baseline instead of the live profile.".into()),
            project: Some("patron".into()),
            ..item("told:patron/live-state", WorkState::Failed)
        };
        let short_title_correction = WorkItem {
            title: "verified by a second model".into(),
            status: Some("not so".into()),
            detail: Some("Gemini built it and answered every judge turn while Grok returned errors.".into()),
            project: Some("tstack".into()),
            ..item("told:tstack/second-model", WorkState::Failed)
        };
        let compact_ticket = WorkItem {
            title: "INFRA-3647".into(),
            status: Some("conflicts".into()),
            detail: Some("lindy#43807".into()),
            ..item("ticket:INFRA-3647", WorkState::Failed)
        };
        let failed_without_detail = WorkItem {
            title: "Quarterly access review that is well past thirty-two characters".into(),
            status: Some("overdue".into()),
            ..item("due:review", WorkState::Failed)
        };
        let built = build(
            &[],
            &host(vec![section("corrections", vec![
                correction,
                short_title_correction,
                compact_ticket,
                failed_without_detail,
            ])]),
            &WorkPanel::default(),
            0,
            |_| false,
        );
        let flags: Vec<_> = built.lines.iter().filter_map(|line| match line {
            Line::Row(row) => Some((row.item.id.as_ref(), explains_failure(row))),
            _ => None,
        }).collect();
        assert_eq!(flags, [
            ("told:patron/live-state", true),
            ("told:tstack/second-model", true),
            ("ticket:INFRA-3647", false),
            ("due:review", false),
        ]);
    }

    #[test]
    fn reveal_line_jumps_across_unmeasured_rows_to_section_header() {
        let agents: Vec<_> = (0..10).map(|i| item(&format!("agent-{i}"), WorkState::Working)).collect();
        let corrections: Vec<_> = (0..13).map(|i| item(&format!("fix-{i}"), WorkState::Failed)).collect();
        let results = vec![
            WorkItem { image: Some("shot-1.png".into()), ..item("card-1", WorkState::Ready) },
            WorkItem { image: Some("shot-2.png".into()), ..item("card-2", WorkState::Ready) },
        ];
        let built = build(
            &[],
            &host(vec![
                section(AGENTS, agents),
                section("corrections", corrections),
                section(REVIEW, results),
            ]),
            &WorkPanel::default(),
            0,
            |_| false,
        );
        let mut work = Work::default();
        work.install(built.lines);

        let review_head = work.lines.iter().position(|line| matches!(line, Line::Head(head) if head.id == REVIEW)).unwrap();
        let first_result = work.line("review/card-1").unwrap();
        let second_result = work.line("review/card-2").unwrap();
        assert_eq!(first_result, review_head + 1);
        assert!(first_result > 20, "expected review row well below agents and corrections");

        // GPUI's scroll_to_reveal_item stalls at 0 when intervening rows are unmeasured.
        work.list.scroll_to_reveal_item(first_result);
        assert_eq!(work.list.logical_scroll_top().item_ix, 0);

        // reveal_line jumps directly to the "To look at" header above the first result.
        work.reveal_line(first_result);
        assert_eq!(work.list.logical_scroll_top(), ListOffset { item_ix: review_head, offset_in_item: px(0.) });

        // Jumping to a non-first unmeasured row anchors directly on that row.
        work.list.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.) });
        work.reveal_line(second_result);
        assert_eq!(work.list.logical_scroll_top(), ListOffset { item_ix: second_result, offset_in_item: px(0.) });
    }

    #[test]
    fn reveal_top_handoff_anchors_section_header_and_clears_on_highlight() {
        let built = build(
            &[],
            &host(vec![
                section(AGENTS, vec![item("agent-1", WorkState::Working)]),
                section(REVIEW, vec![WorkItem { image: Some("shot-1.png".into()), ..item("card-1", WorkState::Ready) }]),
            ]),
            &WorkPanel::default(),
            0,
            |_| false,
        );
        let mut work = Work::default();
        work.install(built.lines);
        let review_head = work.lines.iter().position(|line| matches!(line, Line::Head(head) if head.id == REVIEW)).unwrap();
        let first_result = work.line("review/card-1").unwrap();

        work.highlight(Some("review/card-1".into()));
        work.reveal_top.set(true);
        work.reveal_line(first_result);
        assert!(!work.reveal_top.get(), "reveal_top must clear after jumping");
        assert_eq!(work.list.logical_scroll_top(), ListOffset { item_ix: review_head, offset_in_item: px(0.) });

        // Subsequent cursor highlight clears any pending reveal_top.
        work.reveal_top.set(true);
        work.highlight(Some("agents/agent-1".into()));
        assert!(!work.reveal_top.get());
    }
}
