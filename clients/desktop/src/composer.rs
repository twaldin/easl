//! Native prompt composer: a dock for a multi-line prompt, `@` mentions, per-target history,
//! and delivery receipts that never claim the host took a prompt before it says so.
//!
//! Return and Shift+Return insert a newline. Command+Return or Ctrl+Return sends. Escape leaves
//! the dock and keeps the draft. Up and Down in an empty dock walk that target's sent prompts.

use super::find::rank_query;
use super::mentions::{Mention, clip};
use super::shortcuts_config::Action;
use super::{ChromeTextSize, input_handler, list_row, no_rows};
use crate::answering::{NOTE_BYTES, Pasted};
use super::icons;
use super::style::{INSET, floating};
use crate::palette::{ACCENT, DONE, ERROR, FOCUS_RING, HAIRLINE, HIGHLIGHT, INK, MUTED, RAISED, REVEAL, STALE, rgb, tint};
use crate::terminal::{
    BracketedPaste, MENTION_PASTE_NOT_READY, MENTION_PASTE_TIMED_OUT, PastePermit, PasteReceipt,
    PendingPaste,
};
use crate::text_input::{
    self, Commit, Composition, Did, Doc, Edit, EditIntent, Heard, Kept, Key, LINES, Paste, TextInput,
    Waiting,
};
use easl_desktop::{BoardObject, Kind, Link, Scene, TransportError};
use gpui::{Context, Div, FontWeight, Keystroke, MouseButton, Pixels, ScrollHandle, Task, Window, div, prelude::*, px, relative};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::{ops::Range, path::Path, rc::Rc, sync::Arc};
use std::time::{Duration, Instant};

#[path = "composer_disk.rs"]
mod composer_disk;
#[path = "composer_old_host.rs"]
mod old_host;

const MARK: char = '\u{FFFC}';
const HISTORY_LIMIT: usize = 100;
const PICKER_ROWS: usize = 8;
/// The bar at 100% chrome text: its "To" line, its one line of text while it has no keys, and a line of text.
const TO: f32 = 32.;
const CLOSED: f32 = 34.;
const LINE: f32 = 20.;
/// The space beside what the bar holds, and over and under its text while it has the keys.
const SIDE: f32 = 12.;
const OVER: f32 = 8.;
/// How high the row is that says what an agent asks, and the space above that row.
const ASKING: f32 = 24.;
const ASKING_GAP: f32 = 4.;
/// The list of terminals, and the names in it.
const LIST: [f32; 2] = [900., 460.];
const LIST_NAMES: f32 = 230.;
/// The picture of the terminal under the pointer.
const PREVIEW: [f32; 2] = [240., 150.];
/// How much of a mention's name its chip shows, in characters.
const CHIP_NAME: usize = 32;
const SEND_KEY: &str = if cfg!(target_os = "macos") { "⌘↩" } else { "Ctrl+↩" };
const MENTION_READ_TIMEOUT: Duration = Duration::from_secs(10);
const MENTION_READ_TIMED_OUT: &str = "Reading what is mentioned timed out. Mentions were kept.";
const MENTION_UNREADABLE: &str = "Couldn't read what is mentioned. Mentions were kept.";
const MENTION_HOST_TOO_OLD: &str = "Update easl on the board's host to write mentions of parts of tiles as text. Mentions were kept.";
const MENTION_CONTEXT_TOO_LARGE: &str = "Mention context is too large to paste. Mentions were kept.";
const MENTION_PASTE_TIMEOUT: Duration = Duration::from_secs(10);
const MENTION_PASTE_PENDING: &str = "Mentions are being pasted into the terminal.";
const COMMAND_MENTIONS: &str = "Commands and shell escapes take no mentions. Remove the mentions to send; the draft was kept.";
const EPOCH_TIMEOUT: Duration = Duration::from_secs(10);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) enum Dock {
    Top(f64),
    Bottom { footer: f64, bar: Option<Div> },
}

/// A board object the mention picker can stage.
#[derive(Clone, Debug)]
pub(super) struct Item {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub path: String,
    pub excerpt: String,
    pub terminal: bool,
    pub agent: bool,
    /// A terminal whose agent takes mentions beside a prompt. Another one gets them as text.
    pub takes_mentions: bool,
    pub managed_omp: bool,
    pub x: f64,
    pub y: f64,
}

impl Item {
    fn from(object: &BoardObject) -> Self {
        let excerpt = object
            .full_text()
            .or_else(|| object.preview())
            .unwrap_or("");
        let path = if object.kind == Kind::Code {
            object.title().to_owned()
        } else {
            object.media_path.clone().unwrap_or_default()
        };
        Self {
            id: object.id.clone(),
            kind: object.kind.as_str().to_owned(),
            title: object.own_title().unwrap_or("").to_owned(),
            path,
            excerpt: excerpt_of(excerpt),
            terminal: object.kind == Kind::Terminal,
            agent: object.runs_agent(),
            takes_mentions: object.takes_mentions(),
            managed_omp: object.managed_attach(),
            x: object.frame.x,
            y: object.frame.y,
        }
    }

    /// What the board calls it, as its title bar does.
    fn name(&self) -> &str {
        match self.title.as_str() {
            "" if self.terminal => Kind::Terminal.name(),
            "" => &self.id,
            title => title,
        }
    }

    fn label(&self) -> String {
        let name = if self.title.is_empty() {
            self.kind.clone()
        } else {
            clip(&self.title, 28)
        };
        if name == self.kind {
            name
        } else {
            format!("{} {name}", self.kind)
        }
    }

    fn location(&self) -> String {
        if !self.path.is_empty() {
            self.path.clone()
        } else if !self.title.is_empty() {
            self.title.clone()
        } else {
            self.id.clone()
        }
    }

    fn mention(&self) -> Mention {
        let location = self.location();
        // A note goes by its first line, and says no more: its text is Markdown.
        let named = self.kind == Kind::Note.as_str() && !self.title.is_empty();
        let detail = if named || self.excerpt.is_empty() {
            if location == self.title { String::new() } else { location }
        } else if location == self.id {
            self.excerpt.clone()
        } else {
            format!("{location} · {}", self.excerpt)
        };
        Mention::object(&self.id, self.label(), detail)
    }

    fn rest(&self) -> String {
        format!(
            "{}\n{}\n{}\n{}",
            self.kind, self.id, self.path, self.excerpt
        )
    }
}

/// The mention of `object` itself.
pub(super) fn whole(object: &BoardObject) -> Mention {
    Item::from(object).mention()
}

pub(super) fn items(scene: &Scene) -> Vec<Item> {
    scene
        .on_board()
        .filter(|object| !object.archived())
        .map(Item::from)
        .collect()
}

/// The open list of terminals, over the bar.
struct TargetList {
    /// The target whose place the terminal takes that is picked. Without it, that one is added or dropped.
    replacing: Option<String>,
    /// The terminal that is highlighted, whose screen shows.
    at: String,
    scroll: ScrollHandle,
}

/// How a terminal shows on the "To" line and in the list.
struct Choice {
    name: String,
    /// Of its agent's state. A shell has none.
    color: Option<u32>,
    folder: String,
    status: String,
    blocked: bool,
}

impl Choice {
    fn of(object: &BoardObject, viewer: &super::Viewer) -> Self {
        let title = viewer.terminals.name(object).or_else(|| object.own_title().filter(|title| !title.is_empty()))
            .unwrap_or(Kind::Terminal.name());
        // A shell titled with its directory goes by the folder's name.
        let name = if title.starts_with('/') || title.starts_with("~/") {
            title.trim_end_matches('/').rsplit('/').next().filter(|name| !name.is_empty()).unwrap_or(title)
        } else {
            title
        };
        let state = object.terminal_lifecycle().filter(|_| object.runs_agent());
        let (says, color) = match state {
            None => ("Shell", None),
            Some("working") => ("Working", Some(ACCENT)),
            Some("blocked") => ("Needs you", Some(STALE)),
            Some("done") if object.terminal_needs_seen() => ("Done", Some(DONE)),
            Some(_) => ("Idle", Some(MUTED)),
        };
        // An idle agent's message is its last turn's.
        let message = object.terminal_lifecycle_message().map(str::trim)
            .filter(|text| !text.is_empty() && !matches!(says, "Shell" | "Idle"));
        let folder = object.terminal_cwd().unwrap_or_default();
        let home = std::env::home_dir().and_then(|home| Some(Path::new(folder).strip_prefix(home).ok()?.display().to_string()));
        Self {
            name: name.to_owned(),
            color,
            folder: match home {
                Some(rest) if rest.is_empty() => "~".into(),
                Some(rest) => format!("~/{rest}"),
                None => folder.to_owned(),
            },
            status: message.map_or_else(|| says.to_owned(), |text| format!("{says}: {}", super::short_line(text))),
            blocked: state == Some("blocked"),
        }
    }
}

/// A terminal whose agent waits for the user to say something.
struct Asking {
    id: String,
    name: String,
    says: String,
}

fn waiting(scene: &Scene) -> impl Iterator<Item = &BoardObject> {
    scene.on_board().filter(|object| object.terminal_lifecycle() == Some("blocked") && !object.archived())
}

/// The terminals of the board whose agents wait, in reading order.
fn asking(scene: &Scene) -> Vec<Asking> {
    let mut found: Vec<_> = waiting(scene).collect();
    found.sort_by(|a, b| a.frame.y.total_cmp(&b.frame.y).then(a.frame.x.total_cmp(&b.frame.x)));
    found.into_iter().map(|object| Asking {
        id: object.id.clone(),
        name: object.own_title().filter(|title| !title.is_empty()).unwrap_or(object.kind.as_str()).to_owned(),
        says: object.terminal_lifecycle_message().map_or_else(|| "a question or approval".into(), |text| super::short_line(text.trim())),
    }).collect()
}

/// A staged mention. `staged_at` is RFC 3339, which easld accepts beside API seconds.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Staged {
    pub id: String,
    order: u64,
    pub mention: Mention,
    pub staged_at: String,
    pub edited: bool,
}

impl Staged {
    fn wire(&self, id: &str) -> Value {
        json!({
            "id": id,
            "target": self.mention.target,
            "label": self.mention.label,
            "stagedAt": self.staged_at,
            "edited": self.edited,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Saved {
    text: String,
    tokens: Vec<Staged>,
    board: BoardScope,
}

struct HistoryEntry {
    id: u64,
    saved: Saved,
}

type History = HashMap<String, Vec<Arc<HistoryEntry>>>;

type BoardScope = (Option<Link>, String);

#[derive(Clone, Debug)]
struct Draft {
    input: TextInput,
    tokens: Vec<Staged>,
    // Receipts own their chips independently of the authored span around them.
    returned: HashSet<String>,
    restored: Vec<Restored>,
    anchors: Vec<Anchor>,
}

#[derive(Clone, Debug)]
struct Restored {
    batch: u64,
    order: usize,
    bytes: Range<usize>,
    text_edited: bool,
    // A deduplicated chip still belongs at this byte offset if its visible copy is consumed.
    hidden_chips: Vec<(usize, String)>,
}

#[derive(Clone, Debug)]
struct Anchor {
    at: usize,
    // At equal byte offsets, refusals with order <= before follow this anchor.
    before: usize,
    kind: AnchorKind,
}

#[derive(Clone, Debug)]
enum AnchorKind {
    Chip { id: String, fragment: &'static str },
    // Only synthetic spaces are collapsed or dropped; authored whitespace stays in TextInput.
    Separator { shown: bool },
}

impl Anchor {
    fn owns(&self, id: &str) -> bool {
        matches!(&self.kind, AnchorKind::Chip { id: owned, .. } if owned == id)
    }

    fn end(&self) -> usize {
        self.at + usize::from(matches!(self.kind, AnchorKind::Separator { shown: true }))
    }
}

struct ByteSplice {
    removed: Range<usize>,
    inserted: usize,
}

impl ByteSplice {
    fn map(&self, at: usize, after: bool) -> usize {
        if at < self.removed.start || at == self.removed.start && !after {
            at
        } else {
            self.removed.start + self.inserted + at.saturating_sub(self.removed.end)
        }
    }
}

enum Insertion {
    Prepend,
    Typed,
    Anchor { after: usize, before: usize },
    Refusal { order: usize, slot: usize },
}

enum JoinEdit {
    Normalize,
    RemoveChip(usize),
    RestoreChip(Range<usize>),
}

#[derive(Default)]
struct DraftChange {
    field_changed: bool,
    chips_changed: bool,
}

impl DraftChange {
    fn redraw(&self) -> bool {
        self.field_changed || self.chips_changed
    }
}

struct Restoring {
    saved: Saved,
    batch: Option<u64>,
}

impl Restoring {
    fn can_replace_chip(&self) -> bool {
        self.batch.is_some() && !self.saved.tokens.is_empty()
    }
}

impl Default for Draft {
    fn default() -> Self {
        Self {
            input: TextInput::new(String::new(), LINES),
            tokens: Vec::new(),
            returned: HashSet::new(),
            restored: Vec::new(),
            anchors: Vec::new(),
        }
    }
}

impl Draft {
    fn remove_chip(&mut self, waiting: &mut Waiting<Self>, index: usize, include_space: bool) -> bool {
        let text = self.input.text();
        let Some(at) = mark_offset(text, index) else { return false };
        let intent = EditIntent::ChipRemoval;
        let mut bytes = if include_space { chip_range(text, at) } else { at..at + MARK.len_utf8() };
        self.constrain_removal(intent, &mut bytes, &mut []);
        waiting.type_with_intent(self, Some(Kept::new(bytes)), "", intent).is_some_and(Did::redraw)
    }

    fn remove_chips(&mut self, waiting: &mut Waiting<Self>, mut matching: impl FnMut(&Staged) -> bool) -> bool {
        let mut changed = false;
        for index in (0..self.tokens.len()).rev() {
            if matching(&self.tokens[index]) {
                changed |= self.remove_chip(waiting, index, false);
            }
        }
        changed
    }

    fn prepend(&mut self, Restoring { mut saved, batch }: Restoring) -> bool {
        let before = self.restored.last().map_or(0, |r| r.order);
        let mut prefix = Vec::new();
        if batch.is_none() {
            let prior = self.tokens.len();
            for token in saved.tokens.drain(..) {
                self.returned.insert(token.id.clone());
                if let Some(index) = self.tokens.iter().position(|kept| kept.id == token.id) {
                    if index >= prior {
                        continue;
                    }
                    let at = mark_offset(self.input.text(), index).expect("chip in draft");
                    if self.restored.iter().any(|r| r.bytes.contains(&at))
                        && !self.anchors.iter().chain(&prefix).any(|anchor: &Anchor| anchor.owns(&token.id))
                    {
                        prefix.push(Anchor {
                            at: saved.text.len(),
                            before,
                            kind: AnchorKind::Chip { id: token.id, fragment: "\u{FFFC}" },
                        });
                    }
                } else {
                    saved.text.push(MARK);
                    self.tokens.push(token);
                }
            }
            if saved.text.is_empty() && prefix.is_empty() {
                return false;
            }
            let added = self.tokens.len() - prior;
            self.tokens.rotate_right(added);
        } else if !saved.tokens.is_empty() {
            for index in (0..self.tokens.len()).rev() {
                let token = &self.tokens[index];
                if saved.tokens.iter().any(|incoming| incoming.id == token.id) {
                    let text = self.input.text();
                    let at = mark_offset(text, index).expect("chip in draft");
                    let marker = at..at + MARK.len_utf8();
                    let bytes = if let Some(owner) = self.restored.iter_mut().find(|r| r.bytes.contains(&at)) {
                        let offset = at - owner.bytes.start;
                        let slot = owner.hidden_chips.partition_point(|(at, _)| *at <= offset);
                        owner.hidden_chips.insert(slot, (offset, token.id.clone()));
                        marker
                    } else {
                        let mut bytes = chip_range(text, at);
                        if self.restored.iter().any(|r| {
                            bytes.start < r.bytes.end && r.bytes.start < bytes.end
                        }) || self.anchors.iter().any(|anchor| {
                            (bytes.start < at && anchor.end() > bytes.start && anchor.at <= at)
                                || (bytes.end > marker.end && anchor.at == marker.end)
                        }) {
                            bytes = marker;
                        }
                        let fragment = match &text[bytes.clone()] {
                            " \u{FFFC}" => " \u{FFFC}",
                            "\u{FFFC} " => "\u{FFFC} ",
                            _ => "\u{FFFC}",
                        };
                        let before = self.restored.iter().rev()
                            .find(|r| bytes.end <= r.bytes.start).map_or(0, |r| r.order);
                        let slot = self.anchors.partition_point(|anchor| anchor.at <= bytes.start);
                        self.anchors.insert(slot, Anchor {
                            at: bytes.start,
                            before,
                            kind: AnchorKind::Chip { id: token.id.clone(), fragment },
                        });
                        bytes
                    };
                    self.tokens.remove(index);
                    self.remove_restored_bytes(bytes);
                }
            }
        }
        let body_len = saved.text.len();
        let prior = self.input.len();
        if prior != 0 || !self.anchors.is_empty() || self.restored.iter().any(|r| !r.hidden_chips.is_empty()) {
            let shown = body_len != 0 && prior != 0;
            prefix.push(Anchor { at: body_len, before, kind: AnchorKind::Separator { shown } });
            if shown {
                saved.text.push(' ');
            }
        }
        self.insert_bytes(0, &saved.text, Insertion::Prepend);
        self.tokens.splice(..0, saved.tokens);
        self.anchors.splice(..0, prefix);
        if let Some(batch) = batch {
            self.restored.push(Restored {
                batch,
                order: self.anchors.iter().map(|anchor| anchor.before).max().unwrap_or(0).max(before) + 1,
                bytes: 0..body_len,
                text_edited: false,
                hidden_chips: Vec::new(),
            });
        }
        let joined = self.reconcile_separators(JoinEdit::Normalize);
        joined || !saved.text.is_empty()
    }

    fn consume(&mut self, batch: u64) {
        let Some(index) = self.restored.iter().position(|restored| restored.batch == batch) else {
            return;
        };
        let bytes = self.restored.remove(index).bytes;
        let text = self.input.text();
        let first = marks_in(&text[..bytes.start]);
        let count = marks_in(&text[bytes.clone()]);
        let shared: Vec<_> = self.tokens.drain(first..first + count)
            .filter(|token| {
                self.anchors.iter().any(|anchor| anchor.owns(&token.id))
                    || self.restored.iter().any(|r| r.hidden_chips.iter().any(|(_, id)| *id == token.id))
            })
            .collect();
        self.remove_restored_bytes(bytes);
        for token in shared {
            self.rehome_chip(token);
        }
        self.reconcile_separators(JoinEdit::Normalize);
    }

    fn rehome_chip(&mut self, token: Staged) {
        if let Some(slot) = self.anchors.iter().position(|anchor| anchor.owns(&token.id)) {
            let Anchor { at, before, kind: AnchorKind::Chip { fragment, .. } } = self.anchors.remove(slot) else {
                unreachable!("chip anchor");
            };
            self.tokens.insert(marks_in(&self.input.text()[..at]), token);
            self.insert_bytes(at, fragment, Insertion::Anchor { after: slot, before });
            self.reconcile_separators(JoinEdit::RestoreChip(at..at + fragment.len()));
            return;
        }
        // Restorations are kept in reverse draft order, including empty ones.
        let (index, slot) = self.restored.iter().enumerate().rev().find_map(|(index, restored)| {
            restored.hidden_chips.iter().position(|(_, id)| *id == token.id).map(|slot| (index, slot))
        }).expect("shared chip");
        let owner = &mut self.restored[index];
        let (offset, _) = owner.hidden_chips.remove(slot);
        let at = owner.bytes.start + offset;
        let order = owner.order;
        self.tokens.insert(marks_in(&self.input.text()[..at]), token);
        self.insert_bytes(at, "\u{FFFC}", Insertion::Refusal { order, slot });
        self.reconcile_separators(JoinEdit::RestoreChip(at..at + MARK.len_utf8()));
    }

    fn insert_bytes(&mut self, at: usize, text: &str, insertion: Insertion) {
        if !text.is_empty() {
            self.move_metadata_for_insert(at, text.len(), insertion);
            self.input.replace_preserving_view(at..at, text);
        }
    }

    fn move_metadata_for_insert(&mut self, at: usize, len: usize, insertion: Insertion) {
        let edit = ByteSplice { removed: at..at, inserted: len };
        for (index, anchor) in self.anchors.iter_mut().enumerate() {
            let after = match insertion {
                Insertion::Prepend => true,
                Insertion::Typed => anchor.at != anchor.end(),
                Insertion::Anchor { after, .. } => index >= after,
                Insertion::Refusal { order, .. } => anchor.before < order,
            };
            anchor.at = edit.map(anchor.at, after);
        }
        for restored in &mut self.restored {
            let start = restored.bytes.start;
            let end = restored.bytes.end;
            let after = match insertion {
                Insertion::Prepend | Insertion::Typed => true,
                Insertion::Anchor { before, .. } => restored.order <= before,
                Insertion::Refusal { order, .. } => restored.order < order,
            };
            let owner_slot = match insertion {
                Insertion::Refusal { order, slot } if restored.order == order => Some(slot),
                _ => None,
            };
            if owner_slot.is_some() || start < at && at < end {
                for (index, (offset, _)) in restored.hidden_chips.iter_mut().enumerate() {
                    *offset = edit.map(start + *offset, owner_slot.is_none_or(|slot| index >= slot)) - start;
                }
                restored.bytes.end = edit.map(end, true);
            } else if start > at || start == at && after {
                restored.bytes = edit.map(start, true)..edit.map(end, true);
            }
        }
    }

    // Unrelated restorations only collapse existing spaces. A dormant join can show again
    // only at the edge of the chip that just took its displaced position.
    fn reconcile_separators(&mut self, edit: JoinEdit) -> bool {
        let mut changed = false;
        let mut end = self.anchors.len();
        while end != 0 {
            let mut first = end - 1;
            while first != 0 && self.anchors[first - 1].end() == self.anchors[first].at {
                first -= 1;
            }
            let start = self.anchors[first].at;
            let tail = self.anchors[end - 1].end();
            let affected = match &edit {
                JoinEdit::Normalize => true,
                JoinEdit::RemoveChip(at) => (start..=tail).contains(at),
                JoinEdit::RestoreChip(bytes) => tail == bytes.start || start == bytes.end,
            };
            if !affected {
                end = first;
                continue;
            }
            let visible_left = start != 0;
            let visible_right = tail != self.input.len();
            let display = if visible_left && visible_right && !matches!(edit, JoinEdit::RemoveChip(_)) {
                let shown = (first..end).rfind(|&slot| {
                    matches!(self.anchors[slot].kind, AnchorKind::Separator { shown: true })
                });
                shown.or_else(|| {
                    let text = self.input.text();
                    if matches!(edit, JoinEdit::RestoreChip(_))
                        && !text[..start].ends_with(char::is_whitespace)
                        && !text[tail..].starts_with(char::is_whitespace)
                    {
                        (first..end).rfind(|&slot| {
                            matches!(self.anchors[slot].kind, AnchorKind::Separator { .. })
                        })
                    } else {
                        None
                    }
                })
            } else {
                None
            };
            let first_chip = (first..end).find(|&i| matches!(self.anchors[i].kind, AnchorKind::Chip { .. }));
            let hidden_refusal = |r: &&Restored| {
                r.bytes.is_empty() && (start..=tail).contains(&r.bytes.start) && !r.hidden_chips.is_empty()
            };
            let mut hidden = self.restored.iter().filter(hidden_refusal);
            let first_refusal = hidden.next_back().map(|r| r.order);
            let last_refusal = hidden.next().map(|r| r.order).or(first_refusal);
            let mut right_chip = false;
            let mut right_join = None;
            for slot in (first..end).rev() {
                let Anchor { at, before, ref kind } = self.anchors[slot];
                let AnchorKind::Separator { shown } = *kind else {
                    right_chip = true;
                    right_join = None;
                    continue;
                };
                let left = visible_left || first_chip.is_some_and(|chip| chip < slot)
                    || first_refusal.is_some_and(|order| order > before);
                let right = visible_right || right_chip || last_refusal.is_some_and(|order| order <= before);
                let keep = left && right && (display == Some(slot) || right_join.is_none_or(|next| {
                    self.restored.iter().any(|r| !r.hidden_chips.is_empty() && next < r.order && r.order <= before)
                }));
                if let JoinEdit::RemoveChip(edited) = edit {
                    let latent = first_chip.is_some() || first_refusal.is_some();
                    if !shown && at == edited && (!keep || !latent) {
                        self.anchors.remove(slot);
                    } else if keep {
                        right_join = Some(before);
                    }
                    continue;
                }
                if keep {
                    right_join = Some(before);
                }
                let display = display == Some(slot);
                if shown && !display {
                    self.remove_restored_bytes(at..at + 1);
                    changed = true;
                } else if !shown && display {
                    self.insert_bytes(at, " ", Insertion::Anchor { after: slot + 1, before });
                    changed = true;
                }
                if keep {
                    self.anchors[slot].kind = AnchorKind::Separator { shown: display };
                } else {
                    self.anchors.remove(slot);
                }
            }
            end = first;
        }
        changed
    }

    fn remove_restored_bytes(&mut self, bytes: Range<usize>) {
        self.input.replace_preserving_view(bytes.clone(), "");
        self.move_metadata_for_delete(bytes);
    }

    fn move_metadata_for_delete(&mut self, bytes: Range<usize>) {
        let edit = ByteSplice { removed: bytes, inserted: 0 };
        let shift = |at| edit.map(at, false);
        for anchor in &mut self.anchors {
            if edit.removed.contains(&anchor.at)
                && matches!(anchor.kind, AnchorKind::Separator { shown: true })
            {
                anchor.kind = AnchorKind::Separator { shown: false };
            }
            anchor.at = shift(anchor.at);
        }
        for restored in &mut self.restored {
            let start = restored.bytes.start;
            let new_start = shift(start);
            for (offset, _) in &mut restored.hidden_chips {
                *offset = shift(start + *offset) - new_start;
            }
            let end = restored.bytes.end;
            restored.bytes = new_start..shift(end);
        }
    }

    fn remove_metadata(&mut self, bytes: Range<usize>, intent: EditIntent) {
        if !self.tokens.is_empty() {
            let text = self.input.text();
            let first = marks_in(&text[..bytes.start]);
            let removed = self.tokens.len() - marks_in(text);
            if removed != 0 {
                let erased = &self.tokens[first..first + removed];
                for token in erased {
                    self.returned.remove(&token.id);
                }
                self.anchors.retain(|anchor| !erased.iter().any(|token| anchor.owns(&token.id)));
                for restored in &mut self.restored {
                    let prior = restored.hidden_chips.len();
                    restored.hidden_chips.retain(|(_, id)| !erased.iter().any(|token| token.id == *id));
                    restored.text_edited |= restored.hidden_chips.len() != prior;
                }
                self.tokens.drain(first..first + removed);
            }
        }
        if !self.anchors.is_empty() {
            let old_len = self.input.len() + bytes.len();
            let mut keep = vec![true; self.anchors.len()];
            let mut run_end = self.anchors.len();
            while run_end != 0 {
                let mut first = run_end - 1;
                while first != 0 && self.anchors[first - 1].end() == self.anchors[first].at {
                    first -= 1;
                }
                let erased_join = self.anchors[first..run_end].iter().any(|anchor| {
                    bytes.contains(&anchor.at) && anchor.end() > anchor.at
                });
                for slot in first..run_end {
                    let anchor = &self.anchors[slot];
                    let erase = match anchor.kind {
                        // A click leaves join layout to reconciliation after the chip is gone.
                        AnchorKind::Separator { shown: true } => {
                            intent != EditIntent::ChipRemoval && bytes.contains(&anchor.at)
                        }
                        AnchorKind::Separator { shown: false } => {
                            // A hidden join sits before the byte at its offset.
                            intent != EditIntent::ChipRemoval
                                && (erased_join || bytes.start < anchor.at && anchor.at < bytes.end)
                        }
                        AnchorKind::Chip { ref id, .. } => {
                            // A directional erase can cover the span without selecting it.
                            intent == EditIntent::UserEdit
                                && !self.returned.contains(id)
                                && self.authored_span_covered(slot, old_len, &bytes)
                        }
                    };
                    keep[slot] = !erase;
                }
                run_end = first;
            }
            let mut index = 0;
            self.anchors.retain(|_| {
                let retained = keep[index];
                index += 1;
                retained
            });
        }
        let prior = self.restored.len();
        self.restored.retain_mut(|restored| {
            if intent == EditIntent::ChipRemoval && restored.bytes.is_empty() {
                return true;
            }
            bytes.end <= restored.bytes.start || bytes.start >= restored.bytes.end
        });
        let start = bytes.start;
        self.move_metadata_for_delete(bytes);
        if self.restored.len() != prior {
            self.drop_visible_chip_anchors();
        }
        if intent == EditIntent::ChipRemoval {
            self.reconcile_separators(JoinEdit::RemoveChip(start));
        }
    }

    fn authored_span_covered(&self, slot: usize, old_len: usize, bytes: &Range<usize>) -> bool {
        let Anchor { at, before, .. } = self.anchors[slot];
        let sep_left = self.anchors[..slot].iter().rev()
            .find(|a| matches!(a.kind, AnchorKind::Separator { .. }))
            .map_or(0, Anchor::end);
        let restored_left = self.restored.iter()
            .filter(|r| {
                r.bytes.end < at
                    || r.bytes.end == at && (!r.bytes.is_empty() || r.order > before)
            })
            .map(|r| r.bytes.end)
            .max()
            .unwrap_or(0);
        let span_start = sep_left.max(restored_left);

        let sep_right = self.anchors[slot + 1..].iter()
            .find(|a| matches!(a.kind, AnchorKind::Separator { .. }))
            .map_or(old_len, |a| a.at);
        let restored_right = self.restored.iter()
            .filter(|r| {
                r.bytes.start > at
                    || r.bytes.start == at && (!r.bytes.is_empty() || r.order <= before)
            })
            .map(|r| r.bytes.start)
            .min()
            .unwrap_or(old_len);
        let span_end = sep_right.min(restored_right);

        span_start < span_end && bytes.start <= span_start && span_end <= bytes.end
    }

    #[cfg(test)]
    fn assert_metadata_invariants(&self) {
        Self::assert_metadata(&self.input, &self.tokens, &self.returned, &self.restored, &self.anchors);
    }

    #[cfg(test)]
    fn assert_metadata(
        input: &TextInput,
        tokens: &[Staged],
        returned: &HashSet<String>,
        restored: &[Restored],
        anchors: &[Anchor],
    ) {
        let text = input.text();
        let boundary = |at| assert!(text.is_char_boundary(at), "offset {at} in {text:?}");
        let span = |range: Range<usize>| {
            assert!(range.start <= range.end, "{range:?} in {text:?}");
            boundary(range.start);
            boundary(range.end);
        };
        span(input.selection());
        assert_eq!(marks_in(text), tokens.len(), "{text:?}");
        let ids: HashSet<_> = tokens.iter().map(|token| &token.id).collect();
        assert_eq!(ids.len(), tokens.len());
        for (token, (at, _)) in tokens.iter().zip(text.match_indices(MARK)) {
            if returned.contains(&token.id) && restored.iter().any(|r| r.bytes.contains(&at)) {
                assert!(anchors.iter().any(|a| a.owns(&token.id)), "{token:?} in {text:?}");
            }
        }
        assert!(returned.iter().all(|id| ids.contains(id)), "{returned:?} in {text:?}");
        let mut anchor_ids = HashSet::new();
        let mut end = 0;
        for anchor in anchors {
            span(anchor.at..anchor.end());
            assert!(end <= anchor.at, "{anchors:?} in {text:?}");
            end = anchor.end();
            match &anchor.kind {
                AnchorKind::Separator { shown: true } => assert_eq!(&text[anchor.at..end], " "),
                AnchorKind::Separator { shown: false } => {}
                AnchorKind::Chip { id, fragment } => {
                    assert!(ids.contains(id) && anchor_ids.insert(id), "{anchor:?} in {text:?}");
                    assert_eq!(marks_in(fragment), 1);
                }
            }
        }
        let mut end = 0;
        let mut order = usize::MAX;
        let mut batches = HashSet::new();
        for refusal in restored.iter().rev() {
            span(refusal.bytes.clone());
            assert!(end <= refusal.bytes.start && order > refusal.order, "{restored:?} in {text:?}");
            assert!(batches.insert(refusal.batch));
            end = refusal.bytes.end;
            order = refusal.order;
            let mut prior = 0;
            let mut hidden = HashSet::new();
            for (offset, id) in &refusal.hidden_chips {
                assert!(prior <= *offset && *offset <= refusal.bytes.len(), "{refusal:?} in {text:?}");
                boundary(refusal.bytes.start + offset);
                assert!(ids.contains(id) && hidden.insert(id), "{refusal:?} in {text:?}");
                prior = *offset;
            }
        }
    }

    fn drop_visible_chip_anchors(&mut self) {
        let text = self.input.text();
        self.anchors.retain(|anchor| {
            let AnchorKind::Chip { id, .. } = &anchor.kind else { return true };
            !self.tokens.iter().zip(text.match_indices(MARK)).any(|(token, (at, _))| {
                token.id == *id && !self.restored.iter().any(|r| r.bytes.contains(&at))
            })
        });
    }
}

#[derive(Clone)]
enum Insert {
    Text { text: String, original: Option<String> },
    Chip(Box<Staged>),
}

impl Insert {
    fn from_clipboard(text: String) -> Self {
        match scrub_marks(&text) {
            Some(clean) => Self::Text { text: clean, original: Some(text) },
            None => Self::Text { text, original: None },
        }
    }
}

impl Paste for Insert {
    fn text(&self) -> &str {
        match self {
            Self::Text { text, .. } => text,
            Self::Chip(_) => "\u{FFFC}",
        }
    }

    fn original_text(&self) -> Option<&str> {
        match self {
            Self::Text { original, .. } => original.as_deref(),
            Self::Chip(_) => None,
        }
    }

    fn matches_selection(&self, taken: &str, selection: &str) -> bool {
        matches!(self, Self::Text { .. }) && taken == selection
    }
}

impl Doc for Draft {
    type Paste = Insert;

    fn input(&self) -> &TextInput {
        &self.input
    }

    fn input_mut(&mut self) -> &mut TextInput {
        &mut self.input
    }

    fn scrub_text(&self, text: &str) -> Option<String> {
        scrub_marks(text)
    }

    fn can_skip_before_replacement(&self) -> bool {
        self.restored.is_empty() && self.tokens.is_empty() && self.anchors.is_empty()
    }

    fn same_visible_metadata(&self, other: &Self) -> bool {
        self.tokens == other.tokens
    }

    fn constrain_removal(
        &self,
        intent: EditIntent,
        first: &mut Range<usize>,
        rest: &mut [Range<usize>],
    ) {
        if intent != EditIntent::ChipRemoval {
            return;
        }
        let text = self.input.text();
        let owner_at = |at| self.restored.iter().position(|r| r.bytes.contains(&at));
        let marker = std::iter::once(&*first)
            .chain(rest.iter())
            .find_map(|range| text[range.clone()].find(MARK).map(|offset| range.start + offset));
        let owner = marker.and_then(owner_at);
        let owns_space = |at| {
            owner_at(at) == owner && !self.anchors.iter().any(|a| a.at <= at && at < a.end())
        };
        let generated_join = |at| {
            owner_at(at).is_none() && self.anchors.iter().any(|anchor| {
                anchor.at == at && matches!(anchor.kind, AnchorKind::Separator { shown: true })
            })
        };
        for range in std::iter::once(first).chain(rest) {
            if text[range.clone()].starts_with(' ') && !owns_space(range.start) {
                range.start += 1;
            }
            if text[range.clone()].ends_with(' ') && !owns_space(range.end - 1) {
                range.end -= 1;
            }
            // Only generated joins can extend a click's range. Recheck against the live
            // neighbors on replay: a restored selection may separate the chip from its join.
            if let Some(at) = marker {
                let end = at + MARK.len_utf8();
                if *range == (at..end) {
                    if at == 0 && generated_join(end) {
                        range.end += 1;
                    } else if let Some(left) = at.checked_sub(1)
                        && generated_join(left) && (end == text.len() || generated_join(end))
                    {
                        range.start = left;
                    }
                }
            }
        }
    }

    fn removed_with_intent(&mut self, range: Range<usize>, intent: EditIntent) {
        self.remove_metadata(range, intent);
    }

    fn inserted(&mut self, at: usize, len: usize, paste: Option<&Insert>) {
        // A hidden marker stays before text typed at its collapsed position.
        let prior = self.restored.len();
        self.restored.retain_mut(|restored| {
            let span = &restored.bytes;
            restored.text_edited |= span.start <= at && at <= span.end;
            at <= span.start || at >= span.end
        });
        // Typing moves the visible join with the following text, not with the hidden chip.
        // Preserve that chip's side of the join for rehoming without moving the user's text.
        let slot = self.anchors.partition_point(|anchor| anchor.end() <= at);
        if let Some(join) = self.anchors.get(slot)
            && join.at == at && join.end() > at
            && slot != 0 && self.anchors[slot - 1].at == at
            && matches!(self.anchors[slot - 1].kind, AnchorKind::Chip { .. })
        {
            self.anchors.insert(slot, Anchor {
                at,
                before: join.before,
                kind: AnchorKind::Separator { shown: false },
            });
        }
        self.move_metadata_for_insert(at, len, Insertion::Typed);
        if let Some(Insert::Chip(token)) = paste {
            let index = marks_in(&self.input.text()[..at]);
            self.tokens.insert(index, (**token).clone());
        }
        if self.restored.len() != prior {
            self.drop_visible_chip_anchors();
        }
    }
}

struct Approved {
    targets: Vec<usize>,
    created_at: String,
}

/// Retries and parked receipt checks share this ledger; tickets identify only RPC batches.
type Ledger = Rc<RefCell<Submission>>;

struct Submission {
    id: u64,
    draft: Saved,
    targets: Vec<(String, TargetState)>,
    restored: bool,
}

/// Original chips held until a matching composer outcome names them.
#[derive(Clone, Debug)]
struct Hold {
    board: BoardScope,
    terminal: String,
    tokens: Vec<(String, Staged)>,
}

/// What one `agent.prompt` or `agent.prompt_epoch` call is.
#[derive(Clone, Debug)]
pub(super) struct Call {
    pub kind: CallKind,
    pub method: &'static str,
    pub params: Value,
    pub timeout: Duration,
    /// Mentions to write before the text once they are read, as the target takes none beside it.
    pub written: Vec<Staged>,
}

impl Call {
    fn writes_managed_command(&self, scene: &Scene) -> bool {
        !self.written.is_empty()
            && self.params["board"].as_str() == Some(scene.board.as_str())
            && self.params["text"].as_str().is_some_and(omp_command)
            && self.params["target"].as_str().and_then(|id| scene.terminal(id)).is_some_and(BoardObject::managed_attach)
    }
}

fn omp_command(text: &str) -> bool {
    text.trim_start().starts_with(['/', '!', '$'])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CallKind {
    Epoch,
    Prompt { submission: Option<String> },
    Reconcile { submission: String },
}

/// The host's answer, or why it never arrived. A lost reply is not a refusal and not a delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Fault {
    /// The call never reached the host.
    Unsent,
    /// The link died after the call was handed off. The host may have run it.
    Lost,
    /// The host answered with an error. Nothing in that answer is a delivery.
    Refused { code: String, message: String },
    CommandMentions,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Sending,
    Checking,
    Delivered { receipt: String, legacy: bool },
    NotDelivered { detail: String },
    Unconfirmed { detail: String },
}

struct Status {
    lineage: u64,
    phase: Phase,
    retry: Option<Ledger>,
    dismissed: bool,
}

enum TargetState {
    Pending,
    Checking,
    Delivered { receipt: String, legacy: bool },
    Refused { detail: String, retryable: bool },
    Unknown,
    LegacyLost,
}

struct Inflight {
    submission: Option<String>,
    target: usize,
    params: Value,
}

/// A receipt query waiting for the next live connection to the same host. Not a resend.
struct Resume {
    host: Link,
    generation: u64,
    inflight: Vec<Inflight>,
    submitted: Ledger,
}

#[derive(Default)]
struct BoardMemory {
    draft: Draft,
    targets: Vec<String>,
    targets_chosen: bool,
    targets_edited_at: u64,
    history: History,
    last_agent: Option<String>,
    last_terminal: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Picker {
    Closed,
    Open,
    HiddenByPaste,
}

// User edits and picker navigation supersede this anchor; provisional clipboard replies do not.
struct PastePicker {
    range: Kept,
    query: String,
    highlight: PasteHighlight,
}

enum PasteHighlight {
    Open(Option<String>),
    Dismissed { deferred_refresh: bool },
}

impl PastePicker {
    fn at_caret(&self, input: &TextInput) -> bool {
        self.range.range.end == input.caret()
            && input.text().get(self.range.range.clone()) == Some(self.query.as_str())
    }
}

struct MentionPaste {
    board: BoardScope,
    target: String,
    permit: PastePermit,
    chips: HashSet<u64>,
    recalled: Option<u64>,
    confirmed: bool,
}

pub(super) struct Composer {
    /// The measured dock without the mod row, whose current height comes from the viewport.
    pub(super) dock_height: Option<f64>,
    /// Whether `dock_height` has the row of what an agent asks in it.
    dock_asks: bool,
    /// The selection that [`Self::follow_selection`] saw last.
    selected: Option<String>,
    input: TextInput,
    waiting: Waiting<Draft>,
    composition: Composition,
    tokens: Vec<Staged>,
    target_list: Option<TargetList>,
    /// The terminal on the "To" line that the pointer is on.
    hovered: Option<String>,
    returned: HashSet<String>,
    restored: Vec<Restored>,
    anchors: Vec<Anchor>,
    focused: bool,
    board: BoardScope,
    root: String,
    viewer: String,
    items: Vec<Item>,
    /// Kept when the Prompt has no keys too, unlike `items`.
    asking: Vec<Asking>,
    targets: Vec<String>,
    /// False until the user picks targets, including an explicit empty selection.
    targets_chosen: bool,
    // Submission lineages at or below this cutoff cannot implicitly retry.
    targets_edited_at: u64,
    last_agent: Option<String>,
    last_terminal: Option<String>,
    history: History,
    boards: HashMap<BoardScope, BoardMemory>,
    disk: composer_disk::Disk,
    recall: Option<Arc<HistoryEntry>>,
    live: Option<Draft>,
    picker: Picker,
    picker_at: usize,
    paste_picker: Option<PastePicker>,
    mention_paste: Option<MentionPaste>,
    matches: Vec<usize>,
    cursor: usize,
    picker_scroll: Option<ScrollHandle>,
    status: HashMap<BoardScope, Status>,
    notice: Option<String>,
    inflight: Vec<Inflight>,
    submitted: Option<Ledger>,
    approved: Option<Approved>,
    deferred: Vec<Restoring>,
    holds: Vec<Hold>,
    parked: Vec<Resume>,
    /// `agent.prompt` calls emitted. Reconcile and epoch probes are not dispatches.
    prompt_calls: u32,
    /// Host answers that confirmed `typed` or `message`.
    executions: u32,
    ticket: u64,
    seq: u64,
    /// `Some` pins stamps for tests. `None` reads the wall clock at each stamp.
    clock: Option<i64>,
    session: u64,
}

pub(super) enum Pressed {
    Handled,
    /// Printable text. The platform commits it; the composer does not swallow the key.
    Input,
    /// Escape left the dock. The viewer restores the previous key owner.
    Closed,
    Send(u64, Vec<Call>),
    Paste(u64),
    Copy(String),
    Cut(String, u64),
}

impl Composer {
    pub(super) fn new(config: Option<&Path>) -> Self {
        Self::with_clock(None, config)
    }

    /// `clock` pins every stamp. Production uses [`Self::new`], which reads the wall clock.
    #[cfg(test)]
    pub(super) fn at(clock: i64) -> Self {
        Self::with_clock(Some(clock), None)
    }

    fn with_clock(clock: Option<i64>, config: Option<&Path>) -> Self {
        Self {
            // Of a prompt with nothing in it, until the first one measures itself.
            dock_height: None,
            dock_asks: false,
            selected: None,
            target_list: None,
            hovered: None,
            input: TextInput::new(String::new(), LINES),
            waiting: Waiting::default(),
            composition: Composition::default(),
            tokens: Vec::new(),
            returned: HashSet::new(),
            restored: Vec::new(),
            anchors: Vec::new(),
            focused: false,
            board: BoardScope::default(),
            root: String::new(),
            viewer: window_id(),
            items: Vec::new(),
            asking: Vec::new(),
            targets: Vec::new(),
            targets_chosen: false,
            targets_edited_at: 0,
            last_agent: None,
            last_terminal: None,
            history: HashMap::new(),
            boards: HashMap::new(),
            disk: composer_disk::Disk::new(config),
            recall: None,
            live: None,
            picker: Picker::Closed,
            picker_at: 0,
            paste_picker: None,
            mention_paste: None,
            matches: Vec::new(),
            cursor: 0,
            picker_scroll: None,
            status: HashMap::new(),
            notice: None,
            inflight: Vec::new(),
            submitted: None,
            approved: None,
            deferred: Vec::new(),
            holds: Vec::new(),
            parked: Vec::new(),
            prompt_calls: 0,
            executions: 0,
            ticket: 0,
            seq: 0,
            clock,
            session: 0,
        }
    }

    pub(super) fn focused(&self) -> bool {
        self.focused
    }

    #[cfg(test)]
    fn assert_metadata_invariants(&self) {
        Draft::assert_metadata(&self.input, &self.tokens, &self.returned, &self.restored, &self.anchors);
        assert_eq!(self.recall.is_some(), self.live.is_some());
        if let Some(live) = &self.live {
            live.assert_metadata_invariants();
        }
    }

    #[cfg(test)]
    pub(super) fn text(&self) -> &str {
        self.input.text()
    }

    #[cfg(test)]
    pub(super) fn tokens(&self) -> &[Staged] {
        &self.tokens
    }

    #[cfg(test)]
    pub(super) fn targets(&self) -> &[String] {
        &self.targets
    }

    pub(super) fn phase(&self) -> Option<&Phase> {
        self.status.get(&self.board).filter(|status| !status.dismissed).map(|status| &status.phase)
    }

    #[cfg(test)]
    pub(super) fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    #[cfg(test)]
    pub(super) fn prompt_calls(&self) -> u32 {
        self.prompt_calls
    }

    #[cfg(test)]
    pub(super) fn executions(&self) -> u32 {
        self.executions
    }

    pub(super) fn picker_open(&self) -> bool {
        self.picker == Picker::Open
    }

    #[cfg(test)]
    pub(super) fn matches(&self) -> &[usize] {
        &self.matches
    }

    pub(super) fn can_retry(&self) -> bool {
        self.status.get(&self.board).is_some_and(|status| status.retry.is_some())
    }

    #[cfg(test)]
    pub(super) fn visible(&self) -> std::borrow::Cow<'_, str> {
        self.composition.visible(&self.input)
    }

    pub(super) fn input(&self) -> &TextInput {
        &self.input
    }

    pub(super) fn composition(&self) -> &Composition {
        &self.composition
    }

    pub(super) fn session(&self) -> u64 {
        self.session
    }

    pub(super) fn set_session(&mut self, session: u64) {
        self.session = session;
    }

    pub(super) fn open(&mut self) {
        self.focused = true;
        self.notice = self.notice.take().filter(|_| self.inflight.is_empty());
    }

    /// Escape: leave the dock. The draft, mentions, and any unsettled receipt stay.
    pub(super) fn close(&mut self) {
        self.focused = false;
        self.uncompose(false);
        self.dismiss_picker();
        self.target_list = None;
    }

    pub(super) fn sync_scene(
        &mut self,
        scene: &Scene,
        selected: Option<&str>,
        host: Option<&Link>,
    ) {
        self.switch_scope(&scene.board, &scene.root, host);
        self.asking = asking(scene);
        if self.focused {
            self.install_items(items(scene), selected);
        } else {
            self.drop_gone(scene);
            if !self.targets.is_empty() {
                self.name_targets(scene, selected);
            }
            if self.in_use() || self.can_retry() {
                for item in self.items.iter_mut().filter(|item| item.terminal) {
                    if let Some(object) = scene.terminal(&item.id) {
                        (item.agent, item.takes_mentions, item.managed_omp) =
                            (object.runs_agent(), object.takes_mentions(), object.managed_attach());
                    }
                }
            }
        }
    }

    /// The closed bar says where the next prompt goes once there is something for it, and knows only the
    /// terminals that it has seen.
    fn name_targets(&mut self, scene: &Scene, selected: Option<&str>) {
        let named = |id: &String| self.items.iter().any(|item| item.id == *id);
        if self.targets.is_empty() || !self.targets.iter().all(named) {
            self.install_items(items(scene), selected);
        }
    }

    fn switch_scope(&mut self, board: &str, root: &str, host: Option<&Link>) {
        if self.board.1 == board && self.board.0.as_ref() == host {
            return;
        }
        if !self.board.1.is_empty() {
            self.stash();
        }
        self.board = (host.cloned(), board.to_owned());
        self.root = root.to_owned();
        self.load();
        self.items.clear();
        self.notice = None;
        self.target_list = None;
        self.hovered = None;
    }

    #[cfg(test)]
    pub(super) fn sync_items(
        &mut self,
        board: &str,
        root: &str,
        items: Vec<Item>,
        selected: Option<&str>,
    ) {
        self.switch_scope(board, root, None);
        self.install_items(items, selected);
    }

    fn install_items(&mut self, items: Vec<Item>, selected: Option<&str>) {
        let gone = self
            .targets
            .iter()
            .any(|id| !items.iter().any(|item| item.terminal && item.id == *id));
        self.items = items;
        if gone {
            self.targets.retain(|id| {
                self.items.iter().any(|item| item.terminal && item.id == *id)
            });
            self.attachment_changed();
        } else if !self.targets_chosen
            && self.targets.is_empty()
            && self.inflight.is_empty()
            && !self
                .notice
                .as_deref()
                .is_some_and(|notice| notice.contains("may already be present"))
        {
            let target = choose_target(
                || self.items.iter().filter(|item| item.terminal).map(|item| (item.id.as_str(), item.agent)),
                selected,
                self.last_agent.as_deref(),
                self.last_terminal.as_deref(),
            )
            // Nothing says which one it is: the bar names it before anything goes there.
            .or_else(|| {
                let first = |agent: bool| self.items.iter().filter(|item| item.terminal && (item.agent || !agent))
                    .min_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
                first(true).or_else(|| first(false)).map(|item| item.id.as_str())
            });
            self.targets.extend(target.map(str::to_owned));
            self.remember_targets();
            if self
                .notice
                .as_deref()
                .is_some_and(|notice| notice.contains("No terminal"))
            {
                self.notice = None;
            }
        }
        if let Some(list) = &self.target_list {
            let menu = self.menu();
            let first = menu.first().map(|item| item.id.clone());
            let gone = menu.iter().all(|item| item.id != list.at);
            if first.is_none() || list.replacing.as_ref().is_some_and(|old| !self.targets.contains(old)) {
                self.target_list = None;
            } else if gone && let Some((list, first)) = self.target_list.as_mut().zip(first) {
                list.at = first;
            }
        }
        self.refilter();
    }

    /// The board's terminals: those that run an agent, then the others, each in reading order.
    fn menu(&self) -> Vec<&Item> {
        let mut terminals: Vec<_> = self.items.iter().filter(|item| item.terminal).collect();
        terminals.sort_by(|a, b| {
            b.agent.cmp(&a.agent).then(a.y.total_cmp(&b.y)).then(a.x.total_cmp(&b.x)).then_with(|| a.id.cmp(&b.id))
        });
        terminals
    }

    /// Opens the list of terminals, for one to take the place of target `replacing`. The same click again closes it.
    fn list_targets(&mut self, replacing: Option<&str>) {
        if self.target_list.as_ref().is_some_and(|list| list.replacing.as_deref() == replacing) {
            self.target_list = None;
            return;
        }
        let menu = self.menu();
        let first = menu.iter().find(|item| !self.targets.contains(&item.id)).or(menu.first()).map(|item| item.id.clone());
        let Some(at) = replacing.map(str::to_owned).or(first) else { return };
        self.target_list = Some(TargetList { replacing: replacing.map(str::to_owned), at, scroll: ScrollHandle::new() });
        self.hovered = None;
        self.dismiss_picker();
    }

    /// Terminal `id` was picked in the list. Adding keeps the list open for the next one.
    fn pick_target(&mut self, id: &str) {
        let Some(old) = self.target_list.as_ref().and_then(|list| list.replacing.clone()) else {
            // The last one stays.
            if self.targets.iter().ne([id]) {
                self.toggle_target(id);
            }
            return;
        };
        self.target_list = None;
        // It stays as it is, also for a prompt that some of them already got.
        if old == id {
            return;
        }
        self.edit_targets();
        match self.targets.iter().position(|target| *target == old) {
            Some(index) if self.targets.iter().any(|target| target == id) => drop(self.targets.remove(index)),
            Some(index) => id.clone_into(&mut self.targets[index]),
            None => self.targets = vec![id.to_owned()],
        }
        self.remember_targets();
    }

    /// Prompts go to terminal `id` alone.
    fn only_target(&mut self, id: &str) {
        self.edit_targets();
        self.targets = vec![id.to_owned()];
        self.remember_targets();
    }

    /// The terminal whose screen the bar shows, which may be out of view on the board.
    pub(super) fn previewed(&self) -> Option<&str> {
        self.target_list.as_ref().map(|list| list.at.as_str()).or(self.hovered.as_deref())
    }

    pub(super) fn toggle_target(&mut self, id: &str) {
        self.edit_targets();
        if let Some(index) = self.targets.iter().position(|target| target == id) {
            self.targets.remove(index);
        } else if self.items.iter().any(|item| item.terminal && item.id == id) {
            self.targets.push(id.to_owned());
        }
        self.remember_targets();
    }

    #[cfg(test)]
    pub(super) fn set_targets(&mut self, ids: &[&str]) {
        self.edit_targets();
        self.targets = ids
            .iter()
            .filter(|id| self.items.iter().any(|item| item.terminal && item.id == **id))
            .map(|id| (*id).to_owned())
            .collect();
        self.remember_targets();
    }

    pub(super) fn mention_target<'a>(
        &'a self, scene: &'a Scene, typing: Option<&'a str>, selected: Option<&'a str>,
    ) -> Option<&'a str> {
        let terminal = |id: &&str| scene.terminal(id).is_some();
        let dock = self.targets.first().map(String::as_str);
        typing.filter(terminal).or_else(|| {
            if self.targets_chosen {
                return dock;
            }
            dock.filter(terminal)
                .or_else(|| selected.filter(terminal))
                .or_else(|| choose_target(
                    || scene.drawn_terminals().map(|tile| (tile.id.as_str(), tile.runs_agent())),
                    None,
                    self.last_agent.as_deref(),
                    self.last_terminal.as_deref(),
                ))
        })
    }

    /// Terminal `id` took the keys: the bar sends to it from now on, or, if it runs no agent, to
    /// the agent that had them last. A target picked for a draft holds.
    fn terminal_focused(&mut self, id: &str, agent: bool) {
        if agent {
            self.last_agent = Some(id.to_owned());
        }
        self.last_terminal = Some(id.to_owned());
        let drafted = self.input.len() != 0 || !self.tokens.is_empty();
        if self.recall.is_some() || !self.inflight.is_empty() || self.targets_chosen && drafted {
            return;
        }
        let known = |id: &&str| self.items.iter().any(|item| item.terminal && item.id == **id);
        let target = self.last_agent.as_deref().filter(|last| agent || known(last)).unwrap_or(id);
        if self.targets.iter().ne([target]) {
            let target = target.to_owned();
            self.targets_edited_at = self.ticket;
            // An empty bar picks its target as it opens.
            let shown = !self.targets.is_empty() || drafted;
            self.targets.clear();
            self.targets.extend(shown.then_some(target));
        }
        self.targets_chosen = false;
    }

    /// The terminal that is selected gets the next prompt, as one that takes the keys does.
    pub(super) fn follow_selection(&mut self, selected: Option<&str>, scene: &Scene) {
        if self.selected.as_deref() == selected {
            return;
        }
        self.selected = selected.map(str::to_owned);
        if let Some(object) = selected.and_then(|id| scene.terminal(id)) {
            self.terminal_focused(&object.id, object.runs_agent());
        }
    }

    fn edit_targets(&mut self) {
        if self.recall.is_some() {
            self.composition.unmark();
            self.edit_draft(Waiting::cancel);
            self.finish_edit(false);
            if self.recall.is_some() {
                self.restore_live();
            }
        }
        self.targets_edited_at = self.ticket;
        self.targets_chosen = true;
    }

    pub(super) fn remove_mention(&mut self, index: usize) {
        if !self.composition.is_empty() {
            return;
        }
        let field_changed = self.remove_token(index);
        self.finish_edit(field_changed);
    }

    /// Adds `mention` to the draft at the caret, or takes it out if it is there. Returns whether it was
    /// added.
    fn toggle_mention(&mut self, mention: Mention) -> Result<bool, &'static str> {
        if !self.composition.is_empty() || !self.waiting.is_empty() {
            return Err("Finish the composition or clipboard edit before staging mentions.");
        }
        if let Some(index) = self.tokens.iter().position(|token| token.mention.target == mention.target) {
            self.remove_mention(index);
            return Ok(false);
        }
        // What is selected in the draft stays.
        let end = self.input.selection().end;
        self.input.select(end..end);
        let insert = self.chip_of(mention);
        let changed = self.edit_draft(|waiting, draft| waiting.insert_paste(draft, insert, EditIntent::PickerReplace));
        self.finish_edit(changed);
        Ok(true)
    }

    fn remove_last_mention(&mut self) -> bool {
        if !self.composition.is_empty() {
            return false;
        }
        let Some((index, _)) = self.tokens.iter().enumerate().max_by_key(|(_, token)| token.order)
        else { return false };
        let changed = self.edit_draft(|waiting, draft| draft.remove_chip(waiting, index, false));
        self.finish_edit(changed)
    }

    fn clear_mentions(&mut self) -> bool {
        if !self.composition.is_empty() || self.tokens.is_empty() {
            return false;
        }
        let changed = self.edit_draft(|waiting, draft| draft.remove_chips(waiting, |_| true));
        self.finish_edit(changed)
    }

    pub(super) fn commit_text(&mut self, range: Option<std::ops::Range<usize>>, text: &str) -> bool {
        let had_mark = !self.composition.is_empty();
        let commit = self.composition.commit(&self.input, range, text);
        self.apply_commit(commit) || had_mark
    }

    pub(super) fn compose(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        selected: Option<std::ops::Range<usize>>,
    ) -> bool {
        let changed = self.composition.mark(&self.input, range, text, selected, cfg!(target_os = "macos"));
        self.finish_edit(false) || changed
    }

    pub(super) fn uncompose(&mut self, accept: bool) -> bool {
        if accept {
            let had_mark = !self.composition.is_empty();
            let commit = self.composition.accept(&self.input);
            self.apply_commit(commit) || had_mark
        } else {
            let changed = self.composition.unmark();
            self.finish_edit(false) || changed
        }
    }

    fn paste_landed(&mut self, id: u64, pasted: Option<Pasted>) -> bool {
        self.finish_clipboard(|waiting, draft, keep| match pasted {
            Some(paste) if paste.len() > NOTE_BYTES => {
                waiting.too_long(draft, id, paste.size(), keep)
            }
            Some(paste) => waiting.came(draft, id, Some(Insert::from_clipboard(paste.into_text())), keep),
            None => waiting.came(draft, id, None, keep),
        })
    }

    fn finish_clipboard(
        &mut self,
        answer: impl FnOnce(&mut Waiting<Draft>, &mut Draft, &mut [Kept]) -> Option<Heard>,
    ) -> bool {
        if self.picker_open() && !self.waiting.is_empty() {
            self.anchor_picker();
        }
        let before = (!self.deferred.is_empty()).then(|| self.input.clone());
        let marked = self.composition.held();
        let mut picker = self.paste_picker.take();
        let start = usize::from(marked.is_none());
        let end = 1 + usize::from(picker.is_some());
        let empty = || Kept::new(0..0);
        let mut keep = [
            marked.unwrap_or_else(empty),
            picker.as_mut().map_or_else(empty, |picker| std::mem::replace(&mut picker.range, empty())),
        ];
        let heard = self.edit_draft(|waiting, draft| answer(waiting, draft, &mut keep[start..end]));
        let [marked, query] = keep;
        if let Some(picker) = &mut picker {
            picker.range = query;
        }
        let Some(heard) = heard else {
            self.paste_picker = picker;
            return false;
        };
        let moved = self.composition.moved(&self.input, (start == 0).then_some(marked));
        let settled = self.waiting.is_empty();
        let restored_query = picker.as_ref().filter(|picker| picker.at_caret(&self.input));
        let restored = self.settle_edit();
        let same_query = restored_query.is_some_and(|picker| {
            let text = self.input.text();
            let caret = self.input.caret();
            mention_query(text, caret).is_some_and(|(at, _)| text[at..caret] == picker.query)
        });
        let field_changed = match before {
            Some(input) => !input.same_field(&self.input),
            None => heard.field_changed || restored.field_changed,
        };
        let was_open = self.picker_open();
        let mut refresh = field_changed
            && (!heard.paste_kept_text || self.picker != Picker::Closed || restored.field_changed || same_query);
        let mut keep_closed = false;
        if let Some(PastePicker { highlight: PasteHighlight::Dismissed { deferred_refresh }, .. }) = &mut picker {
            keep_closed = same_query || (!settled && !was_open);
            if settled {
                refresh |= *deferred_refresh;
            } else if keep_closed && !same_query {
                *deferred_refresh |= refresh;
            }
        }
        if keep_closed {
            self.picker = Picker::Closed;
        } else if refresh {
            let absent = if self.picker == Picker::HiddenByPaste && !settled {
                Picker::HiddenByPaste
            } else {
                Picker::Closed
            };
            self.cursor = 0;
            self.sync_picker_or(absent);
            if same_query
                && let Some(PastePicker { highlight: PasteHighlight::Open(Some(id)), .. }) = &picker
            {
                self.cursor = self
                    .matches
                    .iter()
                    .take(PICKER_ROWS)
                    .position(|&index| self.items[index].id == *id)
                    .unwrap_or(0);
            }
        } else if self.picker == Picker::HiddenByPaste && settled {
            self.picker = Picker::Closed;
        }
        // A later reply can still change what an already answered paste replaced.
        if !settled {
            self.paste_picker = picker;
        }
        if let Some(size) = heard.refused {
            self.notice = Some(format!("Paste too large ({size}). The draft was kept."));
            return true;
        }
        heard.changed || moved || restored.redraw() || was_open != self.picker_open()
    }

    /// The prompt as the host matches it: each token is `[n]` in order, trimmed.
    #[cfg(test)]
    pub(super) fn prompt_text(&self) -> String {
        numbered(self.input.text())
    }

    pub(super) fn track_mention_paste(&mut self, target: &str) -> (PastePermit, PasteReceipt) {
        let (permit, receipt) = PastePermit::new();
        self.mention_paste = Some(MentionPaste {
            board: self.board.clone(),
            target: target.to_owned(),
            permit: permit.clone(),
            chips: self.tokens.iter().map(|token| token.order).collect(),
            recalled: self.recall.as_ref().map(|entry| entry.id),
            confirmed: false,
        });
        (permit, receipt)
    }

    pub(super) fn refuse_mention_paste_to(&self, target: &str) {
        if let Some(paste) = &self.mention_paste
            && paste.board == self.board && paste.target == target
        {
            paste.permit.refuse(MENTION_PASTE_NOT_READY);
        }
    }

    /// Whether the staged mentions are on their way into `terminal`.
    pub(super) fn pastes_mentions_into(&self, terminal: &str) -> bool {
        self.mention_paste.as_ref().is_some_and(|paste| paste.target == terminal && !paste.confirmed)
    }

    fn land_mention_paste(&mut self, result: Result<(), &'static str>) -> Option<&'static str> {
        let mut paste = self.mention_paste.take()?;
        if paste.board == self.board && self.notice.as_deref() == Some(MENTION_PASTE_PENDING) {
            self.notice = None;
        }
        if let Err(notice) = result {
            return (paste.board == self.board).then_some(notice);
        }
        if paste.board == self.board {
            paste.confirmed = true;
            self.mention_paste = Some(paste);
            self.finish_edit(false);
        } else if paste.recalled.is_none() && let Some(memory) = self.boards.get_mut(&paste.board) {
            memory.draft.remove_chips(&mut Waiting::default(), |token| paste.chips.contains(&token.order));
        }
        None
    }

    pub(super) fn press(&mut self, stroke: &Keystroke) -> Pressed {
        if !self.focused {
            return Pressed::Handled;
        }
        let mods = stroke.modifiers;
        let key = stroke.key.as_str();
        let plain = !mods.alt && !mods.shift && !mods.function;
        let command = (mods.platform != mods.control) && plain;
        if key == "escape" && plain && !mods.platform && !mods.control {
            if !self.composition.is_empty() {
                self.uncompose(false);
                return Pressed::Handled;
            }
            if self.picker != Picker::Closed {
                self.dismiss_picker();
                return Pressed::Handled;
            }
            if self.target_list.take().is_some() {
                return Pressed::Handled;
            }
            self.close();
            return Pressed::Closed;
        }
        if let Some(list) = &self.target_list {
            if plain && !mods.platform && !mods.control {
                match key {
                    "up" | "down" => {
                        self.step_menu(key == "up");
                        return Pressed::Handled;
                    }
                    "enter" => {
                        let id = list.at.clone();
                        self.pick_target(&id);
                        return Pressed::Handled;
                    }
                    _ => {}
                }
            }
            // Any other key closes it, and does what it does.
            self.target_list = None;
        }
        if self.picker_open() && plain && !mods.platform && !mods.control && matches!(key, "up" | "down") {
            self.step_picker(key == "up");
            return Pressed::Handled;
        }
        if key == "enter" && command {
            return match self.begin() {
                Ok((ticket, calls)) => Pressed::Send(ticket, calls),
                Err(()) => Pressed::Handled,
            };
        }
        if key == "enter" && !mods.platform && !mods.control && !mods.alt && !mods.function {
            if self.picker_open() && !mods.shift && !self.matches.is_empty() {
                self.stage_cursor();
                return Pressed::Handled;
            }
            self.composition.unmark();
            self.insert(None, "\n");
            return Pressed::Handled;
        }
        if matches!(key, "up" | "down")
            && plain
            && !mods.platform
            && !mods.control
            && self.composition.is_empty()
            && self.waiting.is_empty()
            && !self.picker_open()
            && self.history_nav()
        {
            if key == "up" {
                self.recall_older();
            } else {
                self.recall_newer();
            }
            return Pressed::Handled;
        }
        let key = self.input.key(stroke);
        match key {
            Some(Key::Edit(edit)) => {
                let canceled_mark = self.composition.unmark() && matches!(edit, Edit::Erase(_));
                let before = self.input.caret();
                let erased = !canceled_mark && self.edit_draft(|waiting, draft| waiting.edit(draft, edit));
                self.finish_edit(erased || before != self.input.caret());
                Pressed::Handled
            }
            Some(Key::Kept) => Pressed::Handled,
            Some(Key::Paste) => {
                self.composition.unmark();
                let selected = !self.input.selection().is_empty();
                self.anchor_picker();
                let id = self.edit_draft(Waiting::paste);
                if selected && self.picker_open() {
                    self.sync_picker_or(Picker::HiddenByPaste);
                }
                Pressed::Paste(id)
            }
            Some(Key::Copy) => Pressed::Copy(self.input.selected().to_owned()),
            Some(Key::Cut) => {
                self.composition.unmark();
                let cut = self.input.selected().to_owned();
                let id = self.edit_draft(Waiting::cut);
                self.sync_picker();
                Pressed::Cut(cut, id)
            }
            None if mods.control || mods.platform || mods.function => Pressed::Handled,
            None => Pressed::Input,
        }
    }

    /// Start a send. The approved text, chips, targets, host generation, and board are frozen
    /// here. An epoch probe does not re-read them.
    pub(super) fn begin(&mut self) -> Result<(u64, Vec<Call>), ()> {
        self.dismiss_picker();
        self.target_list = None;
        self.ready_to_send()?;
        if self.targets.is_empty() {
            self.notice = Some("No terminal to send to. The draft was kept.".into());
            return Err(());
        }
        let implicit = |restored: &Restored| !restored.text_edited && restored.batch > self.targets_edited_at;
        if self.recall.is_none() && self.restored.iter().any(implicit) {
            if let Some(status) = self.status.get(&self.board)
                && status.retry.as_ref().is_some_and(|ledger| {
                    ledger.borrow().targets.iter().all(|(id, state)| {
                        !matches!(state, TargetState::Refused { retryable: true, .. }) || self.targets.contains(id)
                    })
                })
                && self.restored.iter().any(|restored| implicit(restored) && restored.batch == status.lineage)
            {
                return self.retry();
            }
            self.notice = Some(if self.phase().is_some() && self.can_retry() {
                "Use Retry, or edit the restored draft before sending."
            } else {
                "Edit or clear the restored draft before sending."
            }.into());
            return Err(());
        }
        if self.input.text().trim().is_empty() {
            self.notice = Some("Nothing to send.".into());
            return Err(());
        }
        if !self.tokens.is_empty() {
            if self.targets.iter().all(|id| self.asks(id).is_some()) {
                self.notice = Some("An answer takes no mentions. The draft was kept.".into());
                return Err(());
            }
            if self.managed_command(self.input.text(), self.targets.iter()) {
                self.notice = Some(COMMAND_MENTIONS.into());
                return Err(());
            }
        }
        let draft = self.take_draft();
        let draft = Saved {
            text: draft.input.into_text(),
            tokens: draft.tokens,
            board: self.board.clone(),
        };
        if self.recall.is_some() {
            self.restore_live();
        }
        let targets = self.targets.iter().cloned().map(|id| (id, TargetState::Pending)).collect();
        let targets_to_send = (0..self.targets.len()).collect();
        let submitted = Rc::new(RefCell::new(Submission {
            id: self.ticket + 1,
            draft,
            targets,
            restored: false,
        }));
        Ok(self.start(submitted, targets_to_send))
    }

    fn ready_to_send(&mut self) -> Result<(), ()> {
        if self.mention_paste.as_ref().is_some_and(|paste| paste.board == self.board) {
            self.notice = Some(MENTION_PASTE_PENDING.into());
            return Err(());
        }
        if self.approved.is_some() || !self.inflight.is_empty() {
            self.notice = Some("A prompt is still in flight.".into());
            return Err(());
        }
        if !self.composition.is_empty() || !self.waiting.is_empty() {
            self.notice = Some(
                "Finish the composition or clipboard edit before sending. The draft was kept."
                    .into(),
            );
            return Err(());
        }
        Ok(())
    }

    fn start(&mut self, submitted: Ledger, targets: Vec<usize>) -> (u64, Vec<Call>) {
        self.ticket += 1;
        let ledger = submitted.borrow();
        self.status.insert(ledger.draft.board.clone(), Status {
            lineage: ledger.id,
            phase: Phase::Sending,
            retry: None,
            dismissed: false,
        });
        drop(ledger);
        self.notice = None;
        self.approved = Some(Approved {
            targets,
            created_at: rfc3339(self.now()),
        });
        self.submitted = Some(submitted);
        (
            self.ticket,
            vec![Call {
                kind: CallKind::Epoch,
                method: "agent.prompt_epoch",
                params: json!({}),
                timeout: EPOCH_TIMEOUT,
                written: Vec::new(),
            }],
        )
    }

    pub(super) fn land(
        &mut self,
        ticket: u64,
        kind: CallKind,
        result: Result<Value, Fault>,
    ) -> Vec<Call> {
        if ticket != self.ticket {
            return Vec::new();
        }
        match kind {
            CallKind::Epoch => self.land_epoch(result),
            CallKind::Prompt { submission } => {
                self.land_prompt(submission, result).into_iter().collect()
            }
            CallKind::Reconcile { submission } => self
                .land_reconcile(&submission, result)
                .into_iter()
                .collect(),
        }
    }

    pub(super) fn retry(&mut self) -> Result<(u64, Vec<Call>), ()> {
        if !self.can_retry() {
            return Err(());
        }
        self.ready_to_send()?;
        let submitted = Rc::clone(self.status[&self.board].retry.as_ref().expect("retry ledger"));
        let mut ledger = submitted.borrow_mut();
        if !ledger.draft.tokens.is_empty() && self.managed_command(
            &ledger.draft.text,
            ledger.targets.iter().filter(|(_, state)| matches!(state, TargetState::Refused { retryable: true, .. })).map(|(id, _)| id),
        ) {
            let status = self.status.get_mut(&self.board).expect("retry status");
            status.retry = None;
            status.phase = Phase::NotDelivered { detail: COMMAND_MENTIONS.into() };
            return Err(());
        }
        let targets: Vec<_> = ledger.targets.iter_mut().enumerate().filter_map(|(index, (_, state))| {
            if matches!(state, TargetState::Refused { retryable: true, .. }) {
                *state = TargetState::Pending;
                Some(index)
            } else {
                None
            }
        }).collect();
        let lineage = ledger.id;
        if std::mem::take(&mut ledger.restored) {
            if let Some(live) = &mut self.live {
                self.deferred.retain(|restoring| restoring.batch != Some(lineage));
                live.consume(lineage);
            } else if self.restored.iter().any(|r| r.batch == lineage) {
                let before = self.input.clone();
                self.edit_draft(|_, draft| draft.consume(lineage));
                if !before.same_field(&self.input) {
                    self.sync_picker();
                }
            }
        }
        drop(ledger);
        Ok(self.start(submitted, targets))
    }

    /// How high the bar is once it is drawn over `scene`, or over the board that is shown. A tile that the user
    /// goes to on another board must not end up under what its agent asks.
    pub(super) fn height(&self, scene: Option<&Scene>, chrome: ChromeTextSize) -> f64 {
        let row = f64::from(f32::from(chrome.px(ASKING)) + ASKING_GAP);
        let asks = scene.map_or(self.first_asking().is_some(), |scene| {
            // A bar that was never used there has no target yet. Another's becomes the tile that the user goes to.
            let targets = if scene.board == self.board.1 { Some(&self.targets) } else {
                self.boards.iter().find(|(scope, _)| scope.1 == scene.board).map(|(_, memory)| &memory.targets)
            };
            targets.is_some_and(|targets| !targets.is_empty()) && waiting(scene).next().is_some()
        });
        // Until it is first drawn: its "To" line, its one line of text, its edges, and the space below the bar.
        let drawn = self.dock_height.unwrap_or_else(|| f64::from(f32::from(chrome.px(TO + CLOSED)) + 2. + 12.));
        match (self.dock_asks, asks) {
            (false, true) => drawn + row,
            (true, false) => drawn - row,
            _ => drawn,
        }
    }

    pub(super) fn clear_status(&mut self) {
        if let Some(status) = self.status.get_mut(&self.board) {
            status.dismissed = true;
        }
        self.notice = None;
    }

    pub(super) fn render(
        &self, viewer: &super::Viewer, [left, right]: [f32; 2], canvas_height: Pixels, dock: Dock, cx: &Context<super::Viewer>,
    ) -> Div {
        let chrome = viewer.chrome_text();
        let appearance = crate::settings::get().prompt_appearance;
        let top_pinned = matches!(&dock, Dock::Top(_));
        let picking = self.focused && self.picker_open();
        let listing = self.target_list.is_some();
        let mod_row = viewer.mod_prompt(cx);
        let mod_height = mod_row.as_ref().map_or(0., |(height, _)| f64::from(*height));
        let asks = self.first_asking();
        let ask_height = asks.map_or(px(0.), |_| chrome.px(ASKING) + px(ASKING_GAP));
        let tabs = if matches!(&dock, Dock::Bottom { bar: Some(_), .. }) { viewer.tile_bar_height(None, true) } else { 0. };
        let fixed = px((mod_height + tabs) as f32 + 36.) + chrome.px(TO) + ask_height;
        let picker_unit = chrome.px(super::LIST_ROW) + px(4.);
        let picker_capacity = if picking {
            (((canvas_height - fixed - chrome.px(LINE * 2.) - px(INSET * 2.)) / picker_unit) as usize).clamp(1, PICKER_ROWS)
        } else { PICKER_ROWS };
        let list_min = if top_pinned && listing { chrome.px(30.) + px(16.) } else { px(0.) };
        let surface = floating(div());
        let surface = if let Some(corners) = appearance.corners { surface.rounded(chrome.px(f32::from(corners))) } else { surface };
        let mut panel = surface
            .w_full()
            .max_w(chrome.px(f32::from(appearance.max_width)))
            .when(self.focused, |panel| {
                panel.border_color(rgb(FOCUS_RING)).max_h((canvas_height - px(24.) - list_min).max(px(0.)))
            })
            .flex()
            .flex_col()
            .children(top_pinned.then(|| viewer.cover_mod_buttons()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if viewer.composer.target_list.take().is_some() {
                        cx.notify();
                    }
                    if event.click_count == 1 && !viewer.composer.focused {
                        viewer.focus_composer(window, cx);
                    }
                }),
            );
        // What the text needs unfolds toward the canvas, away from the anchored edge.
        let picker = || div().p(px(INSET)).child(self.picker_rows(picker_capacity, chrome, cx));
        panel = panel.children((picking && !top_pinned).then(picker));
        let preview_height = top_pinned.then(|| {
            (canvas_height - px(mod_height as f32 + 64.) - chrome.px(TO)).clamp(px(40.), px(PREVIEW[1]))
        });
        panel = panel.children(mod_row.map(|(_, row)| row)).child(self.to_line(viewer, preview_height, chrome, cx));
        if let Some(asking) = asks {
            panel = panel.child(self.asking_row(asking, chrome, cx));
        }
        let room_for_text = if picking || top_pinned && listing {
            // Keep the focused control usable within the available window. Long drafts scroll.
            let accessory = if picking {
                let shown = picker_capacity.min(self.matches.len()).max(1) as f32;
                picker_unit * shown + px(INSET * 2.)
            } else { list_min + px(8.) };
            let remaining = canvas_height - fixed - accessory;
            (remaining * 2.).min(canvas_height)
        } else {
            if let Some(banner) = self.banner() {
                panel = panel.child(self.banner_row(banner, chrome, cx));
            }
            canvas_height
        };
        panel = panel.child(self.text_row(viewer, room_for_text, chrome, cx))
            .children((picking && top_pinned).then(picker));
        let measure = cx.listener(move |viewer: &mut super::Viewer, bounds: &gpui::Bounds<gpui::Pixels>, window, cx| {
            let height = f64::from(bounds.size.height) - mod_height;
            let changed = viewer.composer.dock_height.is_none_or(|before| (before - height).abs() > 0.5);
            viewer.composer.dock_height = Some(height);
            viewer.composer.dock_asks = viewer.composer.first_asking().is_some();
            // A top dock is painted above floats and their bounds use the last measurement.
            if top_pinned && changed { cx.on_next_frame(window, |_, _, cx| cx.notify()); }
        });
        let room = (canvas_height - px((self.height(None, chrome) + mod_height) as f32 + 20.)).max(list_min);
        let slot = div().absolute().left(px(left)).right(px(right)).px_3();
        let (slot, bar) = match dock {
            Dock::Top(top) => (slot.top(super::pixels(top)).pt_3(), None),
            Dock::Bottom { footer, bar } => (slot.bottom(px(footer as f32)).pb_3(), bar),
        };
        slot
            .flex()
            .justify_center()
            .child(panel)
            .child(gpui::canvas(move |bounds, window, cx| measure(&bounds, window, cx), |_, (), _, _| {})
                .absolute()
                .inset_0())
            // Under the list of terminals, which covers it.
            .children(bar.map(|bar| div().absolute().left_0().right_0().bottom(relative(1.)).child(bar)))
            .children(self.target_list.as_ref().map(|list| {
                let list_dock = div().absolute().left_0().right_0().px_3();
                let list_dock = if top_pinned { list_dock.top(relative(1.)).pt(px(8.)) } else { list_dock.bottom(relative(1.)).pb(px(8.)) };
                list_dock.flex().justify_center().child(self.terminal_list(list, viewer, room, chrome, cx)
                    .children(top_pinned.then(|| viewer.cover_mod_buttons())))
            }))
    }

    /// Whom the prompt goes to, and how much it mentions.
    fn to_line(&self, viewer: &super::Viewer, preview_height: Option<Pixels>, chrome: ChromeTextSize, cx: &Context<super::Viewer>) -> Div {
        let scene = viewer.scene.as_ref();
        // A bar that nobody used yet says where its prompt would go.
        let implied = scene.filter(|_| self.targets.is_empty() && !self.targets_chosen && !self.focused)
            .and_then(|scene| self.mention_target(scene, None, viewer.selection.single()));
        let targets: Vec<&str> = self.targets.iter().map(String::as_str).chain(implied).collect();
        let typing = viewer.terminals.typing().filter(|id| !targets.is_empty() && !targets.contains(id));
        let count = scene.map_or(0, |scene| scene.drawn_terminals().count());
        let shown = |id: &str| scene.and_then(|scene| scene.terminal(id));
        let several = targets.len() > 1;
        let pill = |id: &str, typing: bool| shown(id).map(|object| {
            self.pill(object, typing, several && !typing, viewer, preview_height, cx)
        });
        let lead = if count == 0 {
            match viewer.shortcuts.display(Action::NewTerminal) {
                Some(key) => format!("No terminal yet ({key})"),
                None => "No terminal yet".into(),
            }
        } else {
            "To".into()
        };
        let mentions = self.tokens.len();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(chrome.px(TO))
            .px(px(SIDE))
            .border_b_1()
            .border_color(rgb(HAIRLINE))
            .text_size(chrome.px(12.))
            .font_weight(FontWeight::MEDIUM)
            .child(div().flex_none().text_color(rgb(MUTED)).child(lead))
            .children((!targets.is_empty()).then(|| {
                div().id("composer-targets").flex().min_w_0().items_center().gap(px(6.))
                    .overflow_x_scroll().restrict_scroll_to_axis()
                    .children(targets.iter().filter_map(|id| pill(id, false).map(|pill| pill.flex_none())))
                    .children(typing.and_then(|id| pill(id, true)).map(|pill| pill.flex_none()))
            }))
            .children((count > 0 && (count > 1 || targets.is_empty())).then(|| {
                div()
                    .id("composer-add-target")
                    .flex_none()
                    .cursor_pointer()
                    .text_color(rgb(MUTED))
                    .hover(|add| add.text_color(rgb(INK)))
                    .child(if targets.is_empty() { "Choose a terminal" } else { "+ Add" })
                    .on_mouse_down(MouseButton::Left, cx.listener({
                        let choose = targets.is_empty();
                        move |viewer, event, window, cx| viewer.list_prompt_targets(None, choose, event, window, cx)
                    }))
            }))
            .child(div().flex_1())
            .children((mentions > 0).then(|| {
                div()
                    .flex_none()
                    .px(px(7.))
                    .h(chrome.px(18.))
                    .flex()
                    .items_center()
                    .rounded(px(8.))
                    .bg(tint(REVEAL, 0x24))
                    .text_color(rgb(REVEAL))
                    .text_size(chrome.px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if mentions == 1 { "1 mention".to_owned() } else { format!("{mentions} mentions") })
            }))
    }

    /// A terminal on the "To" line. One that is `typing` has the keys while prompts go elsewhere.
    fn pill(
        &self, object: &BoardObject, typing: bool, removable: bool, viewer: &super::Viewer, preview_height: Option<Pixels>,
        cx: &Context<super::Viewer>,
    ) -> gpui::Stateful<Div> {
        let chrome = viewer.chrome_text();
        let choice = Choice::of(object, viewer);
        let [clicked, hovered, removed] = [(); 3].map(|()| object.id.clone());
        let name = gpui::SharedString::from(choice.name.clone());
        div()
            .id(gpui::SharedString::from(format!("composer-to-{}", object.id)))
            .flex()
            .items_center()
            .gap(px(5.))
            .min_w_0()
            .max_w(chrome.px(240.))
            .h(chrome.px(22.))
            .px(px(8.))
            .rounded(chrome.px(11.))
            .cursor_pointer()
            .when(typing, |pill| pill.text_color(rgb(MUTED)))
            .when(!typing, |pill| pill.bg(tint(INK, 0x21)))
            .hover(|pill| pill.bg(tint(INK, 0x33)).text_color(rgb(INK)))
            .children(choice.color.map(|color| div().flex_none().size(px(6.)).rounded_full().bg(rgb(color))))
            .children(typing.then(|| icons::KEYS.draw(chrome.px(14.), MUTED)))
            .child(div().min_w_0().truncate().child(name))
            .children(removable.then(|| {
                div()
                    .id("remove")
                    .flex_none()
                    .text_color(rgb(MUTED))
                    .hover(|remove| remove.text_color(rgb(INK)))
                    .child("×")
                    .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &gpui::MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if event.click_count == 1 {
                            viewer.composer.hovered = None;
                            viewer.composer.toggle_target(&removed);
                            cx.notify();
                        }
                    }))
            }))
            .on_hover(cx.listener(move |viewer, inside: &bool, _, cx| {
                let at = &mut viewer.composer.hovered;
                if *inside {
                    *at = Some(hovered.clone());
                } else if at.as_ref() == Some(&hovered) {
                    *at = None;
                }
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &gpui::MouseDownEvent, window, cx| {
                if typing {
                    cx.stop_propagation();
                    viewer.composer.hovered = None;
                    viewer.composer.only_target(&clicked);
                    cx.notify();
                } else {
                    viewer.list_prompt_targets(Some(&clicked), false, event, window, cx);
                }
            }))
            .children((self.target_list.is_none() && self.hovered.as_ref() == Some(&object.id)).then(|| {
                let card = floating(div())
                    .p(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(screen_box(object, viewer, chrome).w(px(PREVIEW[0])).h(preview_height.unwrap_or(px(PREVIEW[1]))))
                    .child(div().w(px(PREVIEW[0])).truncate().text_size(chrome.px(12.)).child(choice.name.clone()))
                    .child(div().w(px(PREVIEW[0])).truncate().text_size(chrome.px(11.)).text_color(rgb(MUTED)).child(choice.status.clone()));
                let from = div().absolute().left_0();
                let (from, anchor, gap) = if preview_height.is_some() {
                    (from.bottom_0(), gpui::Anchor::TopLeft, 12.)
                } else {
                    (from.top_0(), gpui::Anchor::BottomLeft, -12.)
                };
                from.child(gpui::deferred(
                    gpui::anchored().anchor(anchor).offset(gpui::point(px(0.), px(gap)))
                        .snap_to_window_with_margin(px(8.)).child(card),
                ))
            }))
    }

    /// The board's terminals by name, with the screen of the one that is highlighted.
    fn terminal_list(
        &self, list: &TargetList, viewer: &super::Viewer, room: Pixels, chrome: ChromeTextSize, cx: &Context<super::Viewer>,
    ) -> Div {
        let menu: Vec<_> = self.menu().into_iter()
            .filter_map(|item| Some((item, viewer.scene.as_ref()?.terminal(&item.id)?)))
            .map(|(item, object)| (item, object, Choice::of(object, viewer)))
            .collect();
        let picked = |id: &String| list.replacing.as_ref().map_or_else(|| self.targets.contains(id), |old| old == id);
        let names = div()
            .id("composer-target-list")
            .min_w_0()
            .w(px(LIST_NAMES))
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&list.scroll)
            .flex()
            .flex_col()
            .gap(px(2.))
            .children(menu.iter().enumerate().map(|(row, (item, _, choice))| {
                let [pointed, clicked] = [(); 2].map(|()| item.id.clone());
                list_row(item.id == list.at)
                    .h(chrome.px(30.))
                    .id(("composer-target", row))
                    .text_size(chrome.px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(div().flex_none().size(px(8.)).rounded_full().when_some(choice.color, |dot, color| dot.bg(rgb(color))))
                    .child(div().flex_1().min_w_0().truncate().child(choice.name.clone()))
                    .children(picked(&item.id).then(|| icons::CHECK.draw(chrome.px(16.), ACCENT)))
                    .on_mouse_move(cx.listener(move |viewer, _: &gpui::MouseMoveEvent, _, cx| {
                        if let Some(list) = viewer.composer.target_list.as_mut().filter(|list| list.at != pointed) {
                            list.at.clone_from(&pointed);
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &gpui::MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if event.click_count == 1 {
                            viewer.composer.pick_target(&clicked);
                            cx.notify();
                        }
                    }))
            }));
        let shown = menu.iter().find(|(item, ..)| item.id == list.at).or(menu.first()).map(|(_, object, choice)| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .text_size(chrome.px(12.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(12.))
                        .h(chrome.px(20.))
                        .child(div().flex_none().max_w(relative(0.6)).truncate().text_size(chrome.px(14.))
                            .font_weight(FontWeight::SEMIBOLD).child(choice.name.clone()))
                        .child(div().flex_1().min_w_0().flex().justify_end()
                            .child(div().min_w_0().truncate().text_color(rgb(MUTED)).child(choice.folder.clone()))),
                )
                .child(div().flex_none().h(chrome.px(18.)).truncate().text_color(rgb(if choice.blocked { STALE } else { MUTED }))
                    .child(choice.status.clone()))
                .child(screen_box(object, viewer, chrome).flex_1().min_h_0().mt(px(6.)))
        });
        floating(div())
            .occlude()
            .w(px(LIST[0]))
            .max_w_full()
            .h(px(LIST[1]).min(room.max(px(0.))))
            .p(px(8.))
            .flex()
            .gap(px(12.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(names)
            .children(shown)
    }

    fn text_row(&self, viewer: &super::Viewer, canvas_height: Pixels, chrome: ChromeTextSize, cx: &Context<super::Viewer>) -> Div {
        let labels: Vec<String> = self.tokens.iter().enumerate()
            // Its spaces keep it on one line.
            .map(|(index, token)| format!(" [{}] {} ", index + 1, clip(&token.mention.name, CHIP_NAME)).replace(' ', "\u{a0}"))
            .collect();
        // Without the keys, it shows its end wherever the caret is.
        let (start, last) = if self.focused { (0, None) } else {
            let (start, last) = self.input.last_line();
            (start, Some(last))
        };
        let before = marks_in(&self.input.text()[..start]);
        let (text, chips) = text_input::render_chips(
            last.as_ref().unwrap_or(&self.input), self.composition.composing(), self.focused, &self.placeholder(viewer),
            (MARK, labels.get(before..).unwrap_or_default()),
        );
        let holds = self.input.len() != 0 || !self.tokens.is_empty();
        let field = div()
            .relative()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            // While it has no keys, its last line shows.
            .when(!self.focused, |field| field.h(chrome.px(LINE)).justify_end())
            .when(self.focused, |field| field.min_h(chrome.px(LINE * 2.)))
            .cursor_text()
            .text_size(chrome.px(13.))
            .line_height(chrome.px(LINE))
            .child(text.flex_none())
            .when(self.focused, |field| field.child(input_handler(cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &gpui::MouseDownEvent, window, cx| {
                let tile = chips.at(event.position).and_then(|chip| viewer.composer.tokens.get(before + chip))
                    .map(|token| token.mention.tile().to_owned());
                if let Some(tile) = tile {
                    cx.stop_propagation();
                    viewer.composer.target_list = None;
                    if event.click_count == 1 {
                        viewer.reveal_mention(&tile, window, cx);
                    }
                }
            }));
        div()
            .flex()
            .gap(px(8.))
            .px(px(SIDE))
            .when(!self.focused, |row| row.flex_none().h(chrome.px(CLOSED)).items_center())
            .when(self.focused, |row| row.py(px(OVER)).items_end().max_h(canvas_height / 2.))
            .child(field)
            .children((holds || self.focused).then(|| {
                div()
                    .id("composer-send")
                    .flex_none()
                    .flex()
                    .items_center()
                    .h(chrome.px(22.))
                    .px(px(7.))
                    .rounded(px(6.))
                    .bg(rgb(ACCENT))
                    .text_color(gpui::white())
                    .text_size(chrome.px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(!holds, |send| send.opacity(0.45))
                    .when(holds, |send| send.cursor_pointer())
                    .child(format!("Send {SEND_KEY}"))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, event: &gpui::MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if holds && event.click_count == 1 && viewer.inspector.is_none() {
                            if let Ok((ticket, calls)) = viewer.composer.begin() {
                                viewer.pump_composer(ticket, calls, cx);
                            }
                            cx.notify();
                        }
                    }))
            }))
    }

    fn placeholder(&self, viewer: &super::Viewer) -> String {
        // The closed bar shows a draft of only blank lines as empty text.
        if self.input.len() != 0 {
            return String::new();
        }
        if let Some(name) = self.answers() {
            return format!("Answer {name} · {SEND_KEY} sends");
        }
        if self.focused {
            return format!("Write a prompt; @ mentions things on the board · {SEND_KEY} sends · Esc leaves");
        }
        let mut says = vec!["Point your agent at anything on the board".to_owned()];
        says.extend(viewer.shortcuts.display(Action::MentionCurrent).map(|key| format!("{key} mentions it")));
        says.extend(viewer.shortcuts.display(Action::WritePrompt).map(|key| format!("{key} writes a prompt")));
        says.join(" · ")
    }

    fn banner(&self) -> Option<String> {
        let phase = self.phase().map(|phase| match phase {
            Phase::Sending => "Sending…".into(),
            Phase::Checking => "Delivery unknown, checking…".into(),
            Phase::Delivered { .. } => "Delivered".into(),
            Phase::NotDelivered { detail } => format!("Not delivered. {detail}"),
            Phase::Unconfirmed { detail, .. } => detail.clone(),
        });
        match (&self.notice, phase) {
            (Some(notice), Some(phase)) => Some(format!("{notice} {phase}")),
            (Some(notice), None) => Some(notice.clone()),
            (None, phase) => phase,
        }
    }

    fn banner_row(&self, text: String, chrome: ChromeTextSize, cx: &Context<super::Viewer>) -> Div {
        let mut row = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px(px(SIDE))
            .pt(px(6.))
            .text_size(chrome.px(12.))
            .text_color(rgb(if self.notice.is_none() && matches!(self.phase(), Some(Phase::Delivered { .. })) {
                ACCENT
            } else {
                ERROR
            }))
            .child(div().flex_1().min_w_0().child(text));
        if self.phase().is_some() && self.can_retry() {
            let board = self.board.clone();
            row = row.child(action_button("Retry", chrome, cx, move |viewer, cx| {
                if viewer.composer.board == board && viewer.inspector.is_none()
                    && let Ok((ticket, calls)) = viewer.composer.retry()
                {
                    viewer.pump_composer(ticket, calls, cx);
                }
                cx.notify();
            }));
        }
        if self.phase().is_some() || self.notice.is_some() {
            row = row.child(action_button("Clear", chrome, cx, |viewer, cx| {
                viewer.composer.clear_status();
                cx.notify();
            }));
        }
        row
    }

    /// What the agent of terminal `id` waits for, if it does.
    fn asks(&self, id: &str) -> Option<&Asking> {
        self.asking.iter().find(|one| one.id == id)
    }

    /// Whose question the Prompt shows: the first that the prompt goes to. What another agent asks shows at its tile.
    fn first_asking(&self) -> Option<&Asking> {
        self.targets.iter().find_map(|id| self.asks(id))
    }

    /// Whom the prompt answers, if it goes to nobody else.
    fn answers(&self) -> Option<&str> {
        let [target] = self.targets.as_slice() else { return None };
        self.asks(target).map(|one| one.name.as_str())
    }

    fn asking_row(&self, one: &Asking, chrome: ChromeTextSize, cx: &Context<super::Viewer>) -> Div {
        let more = self.targets.iter().filter(|id| self.asks(id).is_some()).count() - 1;
        let id = one.id.clone();
        div().flex().flex_none().h(chrome.px(ASKING)).mt(px(ASKING_GAP)).items_center().gap(px(6.)).px(px(SIDE)).text_size(chrome.px(12.))
            .child(icons::NEEDS_YOU.draw(chrome.px(16.), STALE))
            .child(div().flex_none().max_w(relative(0.3)).truncate().font_weight(FontWeight::MEDIUM).text_color(rgb(STALE))
                .child(format!("{} asks:", one.name)))
            .child(div().min_w_0().truncate().child(one.says.clone()))
            .children((more > 0).then(|| div().flex_none().text_color(rgb(MUTED)).child(format!("+{more}"))))
            .child(div().flex_1())
            .child(small_button("Go to", chrome).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |viewer, event: &gpui::MouseDownEvent, window, cx| {
                    if viewer.press_panel(event, window, cx) {
                        viewer.go_to_tile(None, &id, window, cx);
                    }
                }),
            ))
    }

    fn picker_rows(&self, capacity: usize, chrome: ChromeTextSize, cx: &Context<super::Viewer>) -> gpui::AnyElement {
        if self.matches.is_empty() {
            return no_rows("No matching tile.".into()).text_size(chrome.px(13.)).into_any_element();
        }
        let mut col = div().flex().flex_col().gap_1();
        for (row, &index) in self.matches.iter().enumerate().take(PICKER_ROWS) {
            let item = &self.items[index];
            let cursor = row == self.cursor;
            col = col.child(
                list_row(cursor)
                    .h(chrome.px(super::LIST_ROW))
                    .id(("composer-mention", row))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |viewer, event: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if event.click_count == 1 {
                                viewer.composer.point_picker_at(row);
                                viewer.composer.stage_cursor();
                                cx.notify();
                            }
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .text_size(chrome.px(13.))
                                    .child(item.name().to_owned()),
                            )
                            .child(
                                div()
                                    .text_size(chrome.px(11.))
                                    .text_color(rgb(MUTED))
                                    .child(format!(
                                        "{} · {}{}",
                                        item.kind,
                                        item.id,
                                        if item.location().is_empty() {
                                            String::new()
                                        } else {
                                            format!(" · {}", item.location())
                                        }
                                    )),
                            ),
                    ),
            );
        }
        if let Some(scroll) = self.picker_scroll.as_ref().filter(|_| capacity < self.matches.len().min(PICKER_ROWS)) {
            let height = chrome.px(super::LIST_ROW) * capacity as f32 + px(4. * (capacity - 1) as f32);
            col.id("composer-mentions").max_h(height).min_h_0().overflow_y_scroll().track_scroll(scroll).into_any_element()
        } else {
            col.into_any_element()
        }
    }

    /// Whether the bar has something to show while it lacks the keys.
    pub(super) fn in_use(&self) -> bool {
        self.input.len() != 0 || !self.tokens.is_empty() || self.notice.is_some()
            || !self.inflight.is_empty() || self.approved.is_some()
    }

    /// Why each target that refused did, by its name on the board.
    fn failures(&self, targets: &[(String, TargetState)]) -> String {
        targets.iter().filter_map(|(target, state)| match state {
            TargetState::Refused { detail, .. } => {
                let name = self.items.iter().find(|item| item.id == *target).map_or(target.as_str(), Item::name);
                Some(format!("{name}: {detail}"))
            }
            _ => None,
        }).collect::<Vec<_>>().join("; ")
    }

    fn apply_commit(&mut self, commit: Commit) -> bool {
        match commit {
            Commit::Type(at, text) => self.insert(at, &text),
            Commit::Kept(changed) => self.finish_edit(false) || changed,
        }
    }

    fn insert(&mut self, at: Option<Kept>, text: &str) -> bool {
        let did = self.edit_draft(|waiting, draft| {
            waiting.type_with_intent(draft, at, text, EditIntent::UserEdit)
        }).unwrap_or(Did::Kept);
        let refresh_picker = did == Did::Changed || (did == Did::Selected && self.picker_open());
        self.finish_edit(refresh_picker) || did.redraw()
    }

    fn finish_edit(&mut self, field_changed: bool) -> bool {
        let restored = self.settle_edit();
        if field_changed || restored.field_changed {
            self.sync_picker();
        } else if self.picker == Picker::HiddenByPaste && self.waiting.is_empty() {
            self.picker = Picker::Closed;
        }
        if self.waiting.is_empty() {
            self.paste_picker = None;
        }
        field_changed || restored.redraw()
    }

    fn edit_draft<R>(&mut self, edit: impl FnOnce(&mut Waiting<Draft>, &mut Draft) -> R) -> R {
        let mut draft = self.take_draft();
        let result = edit(&mut self.waiting, &mut draft);
        self.put_draft(draft);
        result
    }

    fn take_draft(&mut self) -> Draft {
        Draft {
            input: std::mem::replace(&mut self.input, TextInput::new(String::new(), LINES)),
            tokens: std::mem::take(&mut self.tokens),
            returned: std::mem::take(&mut self.returned),
            restored: std::mem::take(&mut self.restored),
            anchors: std::mem::take(&mut self.anchors),
        }
    }

    fn put_draft(&mut self, draft: Draft) {
        self.input = draft.input;
        self.tokens = draft.tokens;
        self.returned = draft.returned;
        self.restored = draft.restored;
        self.anchors = draft.anchors;
    }

    fn sync_picker(&mut self) {
        self.paste_picker = None;
        self.sync_picker_or(Picker::Closed);
    }

    fn anchor_picker(&mut self) {
        if self.paste_picker.is_some() {
            return;
        }
        let Some((at, _)) = mention_query(self.input.text(), self.input.caret()) else {
            return;
        };
        let range = at..self.input.caret();
        let query = self.input.text()[range.clone()].to_owned();
        let highlight = if self.picker_open() {
            PasteHighlight::Open(self.matches.get(self.cursor).map(|&index| self.items[index].id.clone()))
        } else {
            PasteHighlight::Dismissed { deferred_refresh: false }
        };
        let range = self.edit_draft(|waiting, draft| waiting.keep(draft, range));
        self.paste_picker = Some(PastePicker { range, query, highlight });
    }

    fn dismiss_picker(&mut self) {
        self.picker = Picker::Closed;
        if !self.waiting.is_empty() {
            self.anchor_picker();
        }
        if let Some(picker) = &mut self.paste_picker {
            picker.highlight = PasteHighlight::Dismissed { deferred_refresh: false };
        }
    }

    fn sync_picker_or(&mut self, absent: Picker) {
        if !self.focused {
            self.picker = Picker::Closed;
            self.matches.clear();
            return;
        }
        let Some((at, query)) = mention_query(self.input.text(), self.input.caret()) else {
            self.picker = absent;
            self.matches.clear();
            return;
        };
        self.picker = Picker::Open;
        self.picker_at = at;
        self.target_list = None;
        let mut ranked: Vec<(u8, usize, f64, f64)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                let rank = rank_query(&item.title, &item.rest(), query)?;
                Some((rank, index, item.y, item.x))
            })
            .collect();
        ranked.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(a.2.total_cmp(&b.2))
                .then(a.3.total_cmp(&b.3))
        });
        self.matches = ranked.into_iter().take(50).map(|(_, index, _, _)| index).collect();
        if self.cursor >= self.matches.len().min(PICKER_ROWS) {
            self.cursor = 0;
        }
        self.picker_scroll.get_or_insert_with(ScrollHandle::new).scroll_to_item(self.cursor);
    }

    fn stage_cursor(&mut self) {
        if !self.composition.is_empty() || !self.waiting.is_empty() {
            return;
        }
        let Some(&index) = self.matches.get(self.cursor) else {
            return;
        };
        let item = self.items[index].clone();
        if let Some(existing) = self.tokens.iter().position(|token| token.mention.is_object(&item.id)) {
            self.delete_query();
            self.remove_token(existing);
            self.settle_edit();
            self.dismiss_picker();
            return;
        }
        let insert = self.chip_of(item.mention());
        let caret = self.input.caret();
        let at = self.picker_at.min(caret);
        self.input.select(at..caret);
        self.edit_draft(|waiting, draft| waiting.insert_paste(draft, insert, EditIntent::PickerReplace));
        self.settle_edit();
        self.dismiss_picker();
    }

    fn chip_of(&mut self, mention: Mention) -> Insert {
        let order = self.fresh();
        Insert::Chip(Box::new(Staged {
            id: format!("men_{order:08x}"),
            order,
            mention,
            staged_at: rfc3339(self.now()),
            edited: false,
        }))
    }

    fn delete_query(&mut self) {
        let caret = self.input.caret();
        let at = self.picker_at.min(caret);
        if at < caret {
            self.input.select(at..caret);
            self.edit_draft(|waiting, draft| {
                waiting.type_with_intent(draft, None, "", EditIntent::PickerReplace)
            });
        }
    }

    fn remove_token(&mut self, index: usize) -> bool {
        self.edit_draft(|waiting, draft| draft.remove_chip(waiting, index, true))
    }

    fn history_nav(&self) -> bool {
        self.recall.is_some() || (self.input.text().trim().is_empty() && self.tokens.is_empty())
    }

    fn recall_older(&mut self) {
        let current = self.recall.as_ref().map(|entry| entry.id);
        let Some(entry) = self.primary_history().iter().rev()
            .find(|entry| current.is_none_or(|id| entry.id < id)).cloned()
        else {
            return;
        };
        if current.is_none() {
            self.live = Some(self.take_draft());
        }
        self.show_recall(entry);
    }

    fn recall_newer(&mut self) {
        let Some(current) = &self.recall else {
            return;
        };
        if let Some(entry) = self.primary_history().iter().find(|entry| entry.id > current.id).cloned() {
            self.show_recall(entry);
        } else {
            self.restore_live();
        }
    }

    fn show_recall(&mut self, entry: Arc<HistoryEntry>) {
        self.apply_saved(&entry.saved);
        self.recall = Some(entry);
    }

    fn restore_live(&mut self) {
        let draft = self.live.take().unwrap_or_default();
        self.put_draft(draft);
        self.recall = None;
        if self.flush_restorations().field_changed {
            self.sync_picker();
        }
    }

    fn settle_edit(&mut self) -> DraftChange {
        if !self.waiting.is_empty() || !self.composition.is_empty() {
            return DraftChange::default();
        }
        let mut pasted = false;
        if self.mention_paste.as_ref().is_some_and(|paste| paste.confirmed) {
            let paste = self.mention_paste.take().unwrap();
            let matching = |token: &Staged| paste.chips.contains(&token.order);
            if paste.recalled == self.recall.as_ref().map(|entry| entry.id) || self.recall.is_none() {
                pasted = self.edit_draft(|waiting, draft| draft.remove_chips(waiting, matching));
            } else if paste.recalled.is_none() && let Some(live) = &mut self.live {
                live.remove_chips(&mut Waiting::default(), matching);
            }
        }
        if self.recall.as_ref().is_some_and(|entry| {
            entry.saved.text != self.input.text() || entry.saved.tokens != self.tokens
        }) {
            self.recall = None;
            self.live = None;
        } else if self.recall.is_some() {
            return DraftChange::default();
        }
        let mut change = self.flush_restorations();
        change.field_changed |= pasted;
        change
    }

    fn flush_restorations(&mut self) -> DraftChange {
        if self.deferred.is_empty() {
            return DraftChange::default();
        }
        let deferred = std::mem::take(&mut self.deferred);
        let can_replace_chip = deferred.iter().any(Restoring::can_replace_chip);
        self.apply_restorations(deferred, can_replace_chip)
    }

    fn apply_restorations(
        &mut self,
        restorations: impl IntoIterator<Item = Restoring>,
        can_replace_chip: bool,
    ) -> DraftChange {
        self.edit_draft(|_, draft| {
            // A refusal can displace an existing chip without changing the final field at all.
            let before = (can_replace_chip && !draft.tokens.is_empty()).then(|| {
                let ids: Vec<_> = draft.tokens.iter().map(|token| token.id.clone()).collect();
                (draft.input.clone(), ids)
            });
            let mut changed = false;
            for restoring in restorations {
                changed |= draft.prepend(restoring);
            }
            before.map_or_else(
                || DraftChange { field_changed: changed, chips_changed: false },
                |(input, ids)| DraftChange {
                    field_changed: !input.same_field(&draft.input),
                    chips_changed: ids.iter().ne(draft.tokens.iter().map(|token| &token.id)),
                },
            )
        })
    }

    fn apply_saved(&mut self, saved: &Saved) {
        self.input.set(saved.text.clone());
        self.tokens.clone_from(&saved.tokens);
        self.returned.clear();
        self.restored.clear();
        self.anchors.clear();
    }

    fn primary_history(&self) -> &[Arc<HistoryEntry>] {
        self.history
            .get(self.targets.first().map(String::as_str).unwrap_or(""))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn record_delivery(&mut self, saved: &Saved, target: &str) {
        let history = if saved.board == self.board {
            &mut self.history
        } else {
            &mut self
                .boards
                .get_mut(&saved.board)
                .expect("previous board")
                .history
        }
        .entry(target.to_owned())
        .or_default();
        if history.last().map(|entry| &entry.saved) != Some(saved) {
            if history.len() == HISTORY_LIMIT {
                history.remove(0);
            }
            self.seq += 1;
            // The first HISTORY_LIMIT ordinals belong to history read from disk.
            history.push(Arc::new(HistoryEntry { id: HISTORY_LIMIT as u64 + self.seq, saved: saved.clone() }));
        }
    }

    fn managed_command<'a>(&self, text: &str, mut targets: impl Iterator<Item = &'a String>) -> bool {
        omp_command(text)
            && targets.any(|id| self.asks(id).is_none() && self.items.iter().any(|item| item.id == *id && item.managed_omp))
    }

    fn dispatch_calls(&mut self, epoch: Option<&str>) -> Vec<Call> {
        let Some(approved) = &self.approved else {
            return Vec::new();
        };
        let ledger = self.submitted.as_ref().expect("approved draft").borrow();
        let saved = &ledger.draft;
        if !saved.tokens.is_empty() && self.managed_command(&saved.text, approved.targets.iter().map(|&index| &ledger.targets[index].0)) {
            drop(ledger);
            self.fail_before_dispatch(COMMAND_MENTIONS, false);
            return Vec::new();
        }
        let approved = self.approved.take().expect("approved targets");
        let text = numbered(&saved.text);
        let mut calls = Vec::with_capacity(approved.targets.len());
        for index in approved.targets {
            let target = &ledger.targets[index].0;
            let submission = epoch.map(|_| submission_id());
            let item = self.items.iter().find(|item| item.id == *target);
            // An agent that waits takes the text as its answer, alone.
            let answers = self.asks(target).is_some();
            let writes = !saved.tokens.is_empty() && item.is_some_and(|item| !item.takes_mentions) && !answers;
            let staged = saved
                .tokens
                .iter()
                .filter(|_| !writes && !answers)
                .map(|token| {
                    let id = format!("men_{}", unique_tail());
                    (id, token.clone())
                })
                .collect::<Vec<_>>();
            let mut params = prompt_params(
                target,
                &text,
                &staged,
                &self.viewer,
                epoch,
                submission.as_deref(),
                &approved.created_at,
            );
            params["board"] = json!(saved.board.1);
            if answers {
                params["answer"] = json!(true);
            }
            if !staged.is_empty() {
                self.holds.push(Hold {
                    board: saved.board.clone(),
                    terminal: target.clone(),
                    tokens: staged,
                });
            }
            self.prompt_calls += 1;
            self.inflight.push(Inflight {
                submission: submission.clone(),
                target: index,
                params: params.clone(),
            });
            calls.push(Call {
                kind: CallKind::Prompt { submission },
                method: "agent.prompt",
                params,
                timeout: PROMPT_TIMEOUT,
                written: if writes { saved.tokens.clone() } else { Vec::new() },
            });
        }
        calls
    }

    /// Puts `mentions` before the text of `call`, and of what later asks for its receipt.
    fn write_mentions(&mut self, call: &mut Call, mut mentions: String) {
        mentions.push_str(call.params["text"].as_str().unwrap_or_default());
        call.params["text"] = mentions.into();
        call.written.clear();
        if let CallKind::Prompt { submission } = &call.kind
            && let Some(index) = self.inflight_index(submission.as_deref())
        {
            self.inflight[index].params["text"] = call.params["text"].clone();
        }
    }

    fn land_epoch(&mut self, result: Result<Value, Fault>) -> Vec<Call> {
        match result {
            Ok(value) => {
                let epoch = value.get("promptEpoch").and_then(Value::as_str).unwrap_or("");
                if epoch.is_empty() || epoch.chars().count() > 80 {
                    self.fail_before_dispatch(
                        "Update easl before sending prompts safely (agent.prompt was not sent).", true,
                    );
                    return Vec::new();
                }
                self.dispatch_calls(Some(epoch))
            }
            Err(Fault::Refused { code, message }) if missing_epoch(&code, &message) => {
                self.dispatch_calls(None)
            }
            Err(Fault::Unsent) => {
                self.fail_before_dispatch("Not connected. The prompt was not sent.", true);
                Vec::new()
            }
            Err(Fault::CommandMentions) => {
                self.fail_before_dispatch(COMMAND_MENTIONS, false);
                Vec::new()
            }
            Err(Fault::Lost) | Err(Fault::Refused { .. }) => {
                self.fail_before_dispatch(
                    "Could not confirm safe prompt delivery (agent.prompt was not sent).", true,
                );
                Vec::new()
            }
        }
    }

    fn land_prompt(&mut self, submission: Option<String>, result: Result<Value, Fault>) -> Option<Call> {
        let index = self.inflight_index(submission.as_deref())?;
        let handle = Rc::clone(self.submitted.as_ref().expect("in-flight ledger"));
        let mut ledger = handle.borrow_mut();
        let target = self.inflight[index].target;
        match result {
            Ok(value) => return self.settle_value(&mut ledger, index, &value, false),
            Err(Fault::Unsent) => self.refuse(&mut ledger, index, "not sent".into(), true),
            Err(Fault::CommandMentions) => self.refuse(&mut ledger, index, COMMAND_MENTIONS.into(), false),
            Err(Fault::Lost) => {
                if self.inflight[index].submission.is_some() {
                    return self.check_target(&mut ledger, index);
                }
                ledger.targets[target].1 = TargetState::LegacyLost;
            }
            Err(Fault::Refused { code, message }) => {
                let detail = if code == "invalid_params" && message.starts_with("unknown param board") {
                    "Update the host to send prompts to an exact board and terminal. Nothing was sent.".into()
                } else {
                    format!("{code}: {message}")
                };
                self.refuse(&mut ledger, index, detail, true);
            }
        }
        self.finish_batch(&mut ledger, false);
        None
    }

    fn land_reconcile(&mut self, submission: &str, result: Result<Value, Fault>) -> Option<Call> {
        let index = self.inflight_index(Some(submission))?;
        let handle = Rc::clone(self.submitted.as_ref().expect("in-flight ledger"));
        let mut ledger = handle.borrow_mut();
        match result {
            Ok(value) => self.settle_value(&mut ledger, index, &value, true),
            Err(Fault::Lost | Fault::Unsent) => self.check_target(&mut ledger, index),
            Err(Fault::Refused { .. } | Fault::CommandMentions) => {
                ledger.targets[self.inflight[index].target].1 = TargetState::Unknown;
                self.finish_batch(&mut ledger, false);
                None
            }
        }
    }

    fn check_target(&mut self, ledger: &mut Submission, index: usize) -> Option<Call> {
        ledger.targets[self.inflight[index].target].1 = TargetState::Checking;
        self.checking_phase(ledger);
        self.reconcile_call(index)
    }

    fn refuse(&mut self, ledger: &mut Submission, index: usize, detail: String, retryable: bool) {
        let attempt = &self.inflight[index];
        let (terminal, state) = &mut ledger.targets[attempt.target];
        *state = TargetState::Refused { detail, retryable };
        if let Some(staged) = attempt.params["staged"].as_array() {
            self.holds.retain_mut(|hold| {
                if *terminal == hold.terminal {
                    hold.tokens.retain(|(id, _)| {
                        !staged.iter().any(|item| item["id"].as_str() == Some(id))
                    });
                }
                !hold.tokens.is_empty()
            });
        }
    }

    fn settle_value(&mut self, ledger: &mut Submission, index: usize, value: &Value, reconcile: bool) -> Option<Call> {
        let attempt = &self.inflight[index];
        let (terminal, state) = &mut ledger.targets[attempt.target];
        let delivery = value.get("delivery").and_then(Value::as_str);
        match delivery {
            Some(delivery @ ("typed" | "message")) => {
                let receipt = value.get("message").and_then(Value::as_str)
                    .filter(|message| !message.is_empty())
                    .or(attempt.submission.as_deref())
                    .unwrap_or(delivery)
                    .to_owned();
                *state = TargetState::Delivered { receipt, legacy: attempt.submission.is_none() };
                self.executions += 1;
                self.record_delivery(&ledger.draft, terminal);
            }
            Some("not-delivered") => {
                let detail = value.pointer("/error/message").and_then(Value::as_str)
                    .unwrap_or("The host confirmed this prompt was not delivered.")
                    .to_owned();
                self.refuse(ledger, index, detail, true);
            }
            Some("pending") if reconcile => return self.check_target(ledger, index),
            Some("unknown") => *state = TargetState::Unknown,
            _ if !reconcile && attempt.submission.is_some() => return self.check_target(ledger, index),
            _ => *state = TargetState::Unknown,
        }
        self.finish_batch(ledger, false);
        None
    }

    fn reconcile_call(&self, index: usize) -> Option<Call> {
        let inflight = self.inflight.get(index)?;
        let submission = inflight.submission.clone()?;
        let mut params = inflight.params.clone();
        params["reconcile"] = json!(true);
        Some(Call {
            kind: CallKind::Reconcile { submission },
            method: "agent.prompt",
            params,
            timeout: PROMPT_TIMEOUT,
            written: Vec::new(),
        })
    }

    fn inflight_index(&self, submission: Option<&str>) -> Option<usize> {
        self.inflight.iter().position(|attempt| attempt.submission.as_deref() == submission)
    }

    fn checking_phase(&mut self, ledger: &Submission) {
        let detail = self.failures(&ledger.targets);
        let phase = if detail.is_empty() {
            if self.inflight.iter().any(|attempt| matches!(ledger.targets[attempt.target].1, TargetState::Checking)) {
                Phase::Checking
            } else {
                Phase::Sending
            }
        } else {
            Phase::NotDelivered { detail: format!("{detail}. Still checking other targets.") }
        };
        self.report(ledger, phase, false);
    }

    fn finish_batch(&mut self, ledger: &mut Submission, parking: bool) {
        self.inflight.retain(|attempt| {
            let state = &ledger.targets[attempt.target].1;
            matches!(state, TargetState::Pending) || needs_reconcile(attempt, state)
        });
        if !parking && self.inflight.iter().any(|attempt| {
            matches!(ledger.targets[attempt.target].1, TargetState::Pending | TargetState::Checking)
        }) {
            self.checking_phase(ledger);
            return;
        }
        let refused = ledger.targets.iter().any(|(_, state)| matches!(state, TargetState::Refused { .. }));
        let retry = ledger.targets.iter().any(|(_, state)| matches!(state, TargetState::Refused { retryable: true, .. }));
        let legacy_lost = ledger.targets.iter().any(|(_, state)| matches!(state, TargetState::LegacyLost));
        let unknown = ledger.targets.iter().any(|(_, state)| matches!(state, TargetState::Checking | TargetState::Unknown));
        let phase = if refused {
            let detail = self.failures(&ledger.targets);
            let suffix = match (unknown || legacy_lost, retry) {
                (true, true) => "Delivery unknown for other targets. Retry sends only to the refused targets.",
                (false, true) => "Retry sends only to the refused targets.",
                (true, false) => "Delivery unknown for other targets.",
                (false, false) => "",
            };
            let detail = if suffix.is_empty() { detail } else { format!("{}. {suffix}", detail.trim_end_matches('.')) };
            Phase::NotDelivered { detail }
        } else if legacy_lost {
            Phase::Unconfirmed {
                detail: "Unsupported host: delivery unknown. Resending may run the prompt twice.".into(),
            }
        } else if unknown {
            let waiting = parking && self.inflight.iter().any(|attempt| {
                matches!(ledger.targets[attempt.target].1, TargetState::Checking)
            });
            let detail = if waiting || self.parked.iter().any(|parked| {
                Rc::ptr_eq(&parked.submitted, self.submitted.as_ref().expect("in-flight ledger"))
            }) {
                "Waiting for a connection to check delivery. Ctrl+R / Cmd+R: Reconnect"
            } else {
                "Delivery unknown. Not safe to resend."
            };
            Phase::Unconfirmed { detail: detail.into() }
        } else {
            let receipt = ledger.targets.iter().filter_map(|(_, state)| match state {
                TargetState::Delivered { receipt, .. } => Some(receipt.as_str()),
                _ => None,
            }).collect::<Vec<_>>().join(", ");
            let legacy = ledger.targets.iter().all(|(_, state)| matches!(state, TargetState::Delivered { legacy: true, .. }));
            Phase::Delivered { receipt, legacy }
        };
        self.report(ledger, phase, retry);
        if !ledger.restored && (refused || legacy_lost) {
            ledger.restored = true;
            self.restore(Restoring { saved: ledger.draft.clone(), batch: Some(ledger.id) });
        }
        if self.inflight.is_empty() {
            self.submitted = None;
        }
    }

    fn report(&mut self, ledger: &Submission, phase: Phase, retry: bool) {
        if self.status.get(&ledger.draft.board).is_some_and(|status| status.lineage > ledger.id) {
            return;
        }
        self.status.insert(ledger.draft.board.clone(), Status {
            lineage: ledger.id,
            phase,
            retry: retry.then(|| Rc::clone(self.submitted.as_ref().expect("retry ledger"))),
            dismissed: false,
        });
    }

    fn fail_before_dispatch(&mut self, detail: &str, retryable: bool) {
        let approved = self.approved.take().expect("approved targets");
        let handle = Rc::clone(self.submitted.as_ref().expect("approved ledger"));
        let mut ledger = handle.borrow_mut();
        for target in approved.targets {
            ledger.targets[target].1 = TargetState::Refused { detail: detail.into(), retryable };
        }
        self.report(&ledger, Phase::NotDelivered { detail: detail.into() }, retryable);
        ledger.restored = true;
        self.restore(Restoring { saved: ledger.draft.clone(), batch: Some(ledger.id) });
        self.submitted = None;
    }

    fn restore(&mut self, restoring: Restoring) {
        if restoring.saved.board != self.board {
            self.boards.entry(restoring.saved.board.clone()).or_default().draft.prepend(restoring);
        } else if self.recall.is_some() || !self.waiting.is_empty() || !self.composition.is_empty() {
            // Receipts belong to whichever draft survives recall or the pending edit.
            self.deferred.push(restoring);
        } else {
            let can_replace_chip = restoring.can_replace_chip();
            if self.apply_restorations([restoring], can_replace_chip).field_changed {
                self.sync_picker();
            }
        }
    }

    fn attachment_changed(&mut self) {
        let warning = "The terminal changed. Text may already be present. Nothing was replayed.";
        self.notice = Some(warning.into());
    }

    fn remember_targets(&mut self) {
        for id in &self.targets {
            if self.items.iter().any(|item| item.id == *id && item.agent) {
                self.last_agent = Some(id.clone());
            }
            if self.items.iter().any(|item| item.id == *id && item.terminal) {
                self.last_terminal = Some(id.clone());
            }
        }
    }

    fn stash(&mut self) {
        self.composition.unmark();
        self.edit_draft(Waiting::cancel);
        self.settle_edit();
        if self.recall.is_some() {
            self.restore_live();
        }
        let draft = self.take_draft();
        self.boards.insert(
            self.board.clone(),
            BoardMemory {
                draft,
                targets: std::mem::take(&mut self.targets),
                targets_chosen: self.targets_chosen,
                targets_edited_at: self.targets_edited_at,
                history: std::mem::take(&mut self.history),
                last_agent: self.last_agent.take(),
                last_terminal: self.last_terminal.take(),
            },
        );
    }

    fn load(&mut self) {
        if let Some(memory) = self.boards.remove(&self.board) {
            self.put_draft(memory.draft);
            self.targets = memory.targets;
            self.targets_chosen = memory.targets_chosen;
            self.targets_edited_at = memory.targets_edited_at;
            self.history = memory.history;
            self.last_agent = memory.last_agent;
            self.last_terminal = memory.last_terminal;
        } else {
            self.put_draft(Draft::default());
            self.targets.clear();
            self.targets_chosen = false;
            self.targets_edited_at = 0;
            self.history.clear();
            self.last_agent = None;
            self.last_terminal = None;
        }
        self.recall = None;
        self.live = None;
        self.dismiss_picker();
        self.paste_picker = None;
    }

    pub(super) fn viewer(&self) -> &str {
        &self.viewer
    }

    #[cfg(test)]
    pub(super) fn set_clock(&mut self, clock: i64) {
        self.clock = Some(clock);
    }

    fn now(&self) -> i64 {
        self.clock.unwrap_or_else(unix_now)
    }

    fn park(&mut self, ticket: u64, host: Link, generation: u64) {
        if ticket != self.ticket || self.inflight.is_empty() {
            return;
        }
        let submitted = Rc::clone(self.submitted.as_ref().expect("parked ledger"));
        self.finish_batch(&mut submitted.borrow_mut(), true);
        if self.inflight.is_empty() {
            return;
        }
        self.parked.push(Resume {
            host,
            generation,
            inflight: std::mem::take(&mut self.inflight),
            submitted: self.submitted.take().expect("parked draft"),
        });
    }

    pub(super) fn checking(&self, host: &Link) -> bool {
        self.parked.iter().any(|batch| batch.host == *host)
    }

    pub(super) fn take_resume(&mut self, host: &Link, generation: u64) -> Option<(u64, Vec<Call>)> {
        if self.approved.is_some() || !self.inflight.is_empty() {
            return None;
        }
        let index = self
            .parked
            .iter()
            .position(|batch| batch.host == *host && batch.generation != generation)?;
        let batch = self.parked.remove(index);
        self.inflight = batch.inflight;
        let mut ledger = batch.submitted.borrow_mut();
        for attempt in &self.inflight {
            ledger.targets[attempt.target].1 = TargetState::Checking;
        }
        self.checking_phase(&ledger);
        drop(ledger);
        self.submitted = Some(batch.submitted);
        self.ticket += 1;
        let calls = self
            .inflight
            .iter()
            .enumerate()
            .filter_map(|(index, _)| self.reconcile_call(index))
            .collect();
        Some((self.ticket, calls))
    }

    /// `composer.submitted` drops the hold. `composer.returned` puts those chips back.
    pub(super) fn apply_receipt(
        &mut self,
        event: &str,
        viewer: &str,
        terminal: &str,
        ids: &[String],
    ) -> bool {
        if viewer != self.viewer || !matches!(event, "composer.returned" | "composer.submitted") {
            return false;
        }
        let ids: HashSet<_> = ids.iter().collect();
        let mut applied = false;
        let mut returned = Vec::<(BoardScope, Vec<Staged>)>::new();
        self.holds.retain_mut(|hold| {
            if hold.terminal == terminal {
                for (_, token) in hold.tokens.extract_if(.., |(wire, _)| ids.contains(wire)) {
                    applied = true;
                    if event == "composer.returned" {
                        if let Some((_, tokens)) = returned.iter_mut().find(|(board, _)| *board == hold.board) {
                            tokens.push(token);
                        } else {
                            returned.push((hold.board.clone(), vec![token]));
                        }
                    }
                }
            }
            !hold.tokens.is_empty()
        });
        for (board, tokens) in returned {
            self.restore(Restoring { saved: Saved { text: String::new(), tokens, board }, batch: None });
        }
        applied
    }

    fn drop_gone(&mut self, scene: &Scene) {
        let present = |id: &str| {
            scene.on_board().any(|object| {
                !object.archived() && object.kind == Kind::Terminal && object.id == id
            })
        };
        if self.targets.iter().any(|id| !present(id)) {
            self.targets.retain(|id| present(id));
            self.attachment_changed();
        }
    }

    fn fresh(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn step_picker(&mut self, previous: bool) {
        let count = self.matches.len().min(PICKER_ROWS);
        if count == 0 {
            return;
        }
        let row = if previous {
            (self.cursor + count - 1) % count
        } else {
            (self.cursor + 1) % count
        };
        self.point_picker_at(row);
    }

    fn point_picker_at(&mut self, row: usize) {
        self.cursor = row;
        if let Some(scroll) = &self.picker_scroll { scroll.scroll_to_item(row); }
        self.paste_picker = None;
    }

    fn step_menu(&mut self, previous: bool) {
        let menu = self.menu();
        let Some(list) = &self.target_list else { return };
        let row = menu.iter().position(|item| item.id == list.at).unwrap_or(0);
        let row = if previous { row.saturating_sub(1) } else { (row + 1).min(menu.len().saturating_sub(1)) };
        let Some(at) = menu.get(row).map(|item| item.id.clone()) else { return };
        list.scroll.scroll_to_item(row);
        if let Some(list) = &mut self.target_list {
            list.at = at;
        }
    }

    fn refilter(&mut self) {
        if self.picker_open() {
            self.sync_picker_or(Picker::Closed);
        }
    }
}



fn choose_target<'a, I: Iterator<Item = (&'a str, bool)>>(
    terminals: impl Fn() -> I,
    selected: Option<&str>,
    last_agent: Option<&str>,
    last_terminal: Option<&str>,
) -> Option<&'a str> {
    let known = |id: Option<&str>, agent_only: bool| {
        let id = id?;
        terminals().find_map(|(candidate, agent)| {
            (candidate == id && (!agent_only || agent)).then_some(candidate)
        })
    };
    let only = |agent_only: bool| {
        let mut candidates = terminals().filter_map(|(id, agent)| (!agent_only || agent).then_some(id));
        let first = candidates.next()?;
        candidates.next().is_none().then_some(first)
    };
    known(selected, false)
        .or_else(|| known(last_agent, true))
        .or_else(|| only(true))
        .or_else(|| known(last_terminal, false))
        .or_else(|| only(false))
}

fn mention_query(text: &str, caret: usize) -> Option<(usize, &str)> {
    let head = &text[..caret];
    let at = head.rfind('@')?;
    if at > 0 {
        let before = head[..at].chars().next_back()?;
        if !before.is_whitespace() && before != MARK {
            return None;
        }
    }
    let query = &head[at + 1..];
    if query.chars().any(char::is_whitespace) || query.contains(MARK) {
        return None;
    }
    Some((at, query))
}

fn mark_offset(text: &str, index: usize) -> Option<usize> {
    text.char_indices()
        .filter(|(_, ch)| *ch == MARK)
        .nth(index)
        .map(|(offset, _)| offset)
}

fn numbered(text: &str) -> String {
    let mut number = 0;
    let mut out = String::new();
    for ch in text.chars() {
        if ch == MARK {
            number += 1;
            out.push('[');
            out.push_str(&number.to_string());
            out.push(']');
        } else {
            out.push(ch);
        }
    }
    out.trim().to_owned()
}

fn prompt_params(
    target: &str,
    text: &str,
    tokens: &[(String, Staged)],
    viewer: &str,
    epoch: Option<&str>,
    submission: Option<&str>,
    created_at: &str,
) -> Value {
    let mut params = json!({
        "target": target,
        "text": text,
        "composer": true,
    });
    if let (Some(epoch), Some(submission)) = (epoch, submission) {
        params["submission"] = json!({
            "id": submission,
            "epoch": epoch,
            "createdAt": created_at,
        });
    }
    if !tokens.is_empty() {
        params["viewer"] = json!(viewer);
        params["staged"] = Value::Array(tokens.iter().map(|(id, token)| token.wire(id)).collect());
    }
    params
}

fn missing_epoch(code: &str, message: &str) -> bool {
    code == "invalid_params" && message == "unknown method agent.prompt_epoch"
}

fn needs_reconcile(attempt: &Inflight, state: &TargetState) -> bool {
    attempt.submission.is_some() && matches!(state, TargetState::Checking | TargetState::Unknown)
}

fn chip_range(text: &str, mut at: usize) -> Range<usize> {
    let mut end = at + MARK.len_utf8();
    if text[end..].starts_with(' ') {
        end += 1;
    } else if text[..at].ends_with(' ') {
        at -= 1;
    }
    at..end
}

fn window_id() -> String {
    format!("vw_{}", unique_tail())
}

pub(super) fn submission_id() -> String {
    format!("sub_{}", unique_tail())
}

fn unique_tail() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher;
    use std::sync::{
        LazyLock,
        atomic::{AtomicU64, Ordering},
    };
    static NONCE: LazyLock<(u64, u64)> = LazyLock::new(|| {
        let random = RandomState::new();
        (random.hash_one(0u8), random.hash_one(1u8))
    });
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let (a, b) = *NONCE;
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{a:016x}{b:016x}{n:016x}")
}

/// First 160 characters, newlines as spaces, without reading the rest of a long excerpt.
fn excerpt_of(text: &str) -> String {
    let mut out = String::new();
    let mut count = 0;
    let mut chars = text.chars();
    while count < 160 {
        let Some(ch) = chars.next() else {
            return out;
        };
        out.push(if ch == '\n' { ' ' } else { ch });
        count += 1;
    }
    if chars.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

fn marks_in(text: &str) -> usize {
    text.chars().filter(|ch| *ch == MARK).count()
}

fn scrub_marks(text: &str) -> Option<String> {
    text.contains(MARK).then(|| text.replace(MARK, ""))
}

pub(super) fn rfc3339(secs: i64) -> String {
    let secs = secs.max(0) as u64;
    let days = secs / 86_400;
    let tod = secs % 86_400;
    let (year, month, day) = civil(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

fn civil(mut days: u64) -> (i32, u32, u32) {
    let mut year = 1970i32;
    loop {
        let length = if leap(year) { 366 } else { 365 };
        if days < length {
            break;
        }
        days -= length;
        year += 1;
    }
    let feb = if leap(year) { 29 } else { 28 };
    let months = [31, feb, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut month = 0;
    while month < 12 && days >= months[month] {
        days -= months[month];
        month += 1;
    }
    (year, (month + 1) as u32, (days + 1) as u32)
}

fn leap(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn small_button(label: impl Into<gpui::SharedString>, chrome: ChromeTextSize) -> Div {
    div()
        .flex_none()
        .px_2()
        .py(px(2.))
        .rounded(px(4.))
        .bg(rgb(RAISED))
        .hover(|button| button.bg(rgb(HIGHLIGHT)))
        .text_size(chrome.px(11.))
        .text_color(rgb(INK))
        .cursor_pointer()
        .child(label.into())
}

fn action_button(
    label: impl Into<gpui::SharedString>,
    chrome: ChromeTextSize,
    cx: &Context<super::Viewer>,
    on: impl Fn(&mut super::Viewer, &mut Context<super::Viewer>) + 'static,
) -> Div {
    small_button(label, chrome)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |viewer, event: &gpui::MouseDownEvent, _, cx| {
                cx.stop_propagation();
                if event.click_count == 1 {
                    on(viewer, cx);
                }
            }),
        )
}

/// What terminal `object` shows, in a box that the caller sizes.
fn screen_box(object: &BoardObject, viewer: &super::Viewer, chrome: ChromeTextSize) -> Div {
    let shown = div().flex().items_center().justify_center().rounded(px(7.)).border_1().border_color(rgb(HAIRLINE)).overflow_hidden();
    match viewer.terminals.screen(object) {
        Some(screen) => shown.child(screen.fitted().size_full()),
        None => shown.text_size(chrome.px(12.)).text_color(rgb(MUTED)).child("Its screen can't be read"),
    }
}

impl Drop for Composer {
    fn drop(&mut self) {
        crate::clipboard::abandon(self.session);
    }
}

impl super::Viewer {
    pub(super) fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer.focused()
            || self.scene.is_none()
            || self.drag.is_some()
            || self.dialogs().into_iter().any(|open| open)
        {
            return;
        }
        if self.composer.session() == 0 {
            self.composer.set_session(self.answering.stretch());
        }
        self.prior_input = self.capture_prior();
        self.composer.open();
        if let Some(scene) = &self.scene {
            self.composer
                .install_items(items(scene), self.selection.single());
        }
        self.keyboard.focus(window, cx);
        self.terminals.blur();
        self.browsers.blur();
        self.answering.release();
        self.space_down = false;
        cx.notify();
    }

    /// Opens the list of terminals from the "To" line: to `choose` the first target, for one that takes the place of
    /// `replacing`, or for one more. The bar takes the keys, which step through it.
    fn list_prompt_targets(
        &mut self, replacing: Option<&str>, choose: bool, event: &gpui::MouseDownEvent, window: &mut Window, cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if event.click_count == 1 {
            self.focus_composer(window, cx);
            // A bar that opens takes a terminal by itself, which the user did not choose.
            let default = self.composer.targets.first().filter(|_| choose).cloned();
            self.composer.list_targets(replacing.or(default.as_deref()));
            cx.notify();
        }
    }

    /// Shows tile `id`, which the prompt mentions. The keys stay where they are, and the prompt goes where the bar says.
    fn reveal_mention(&mut self, id: &str, window: &Window, cx: &mut Context<Self>) {
        if !self.availability.records_navigation() || self.drag.is_some() {
            return;
        }
        let Some(after) = self.scene.as_ref().and_then(|scene| self.tile_destination(scene, id, self.camera, window)) else { return };
        self.clear_walk();
        self.terminals.cancel_scroll_for_go_to(&self.browsers);
        self.navigation.jump(&mut self.camera, &mut self.selection, after, id, true);
        self.reconcile_group_selection();
        self.reveal_selected();
        self.composer.selected = Some(id.to_owned());
        cx.notify();
    }

    /// Gives terminal `id` the keys.
    pub(super) fn type_in_terminal(&mut self, id: String) {
        if let Some(object) = self.scene.as_ref().and_then(|scene| scene.terminal(&id)) {
            self.composer.terminal_focused(&id, object.runs_agent());
        }
        self.terminals.focus(id);
    }

    /// Adds `mention` to the prompt, or takes it out if it is there.
    pub(super) fn toggle_mention(&mut self, mention: Mention, cx: &mut Context<Self>) {
        let (name, agent) = (mention.name.clone(), self.agent_for(&mention));
        self.edits.notice = match self.composer.toggle_mention(mention) {
            Ok(true) => {
                if let Some(agent) = agent {
                    self.composer.terminal_focused(&agent, true);
                }
                if let Some(scene) = &self.scene {
                    self.composer.name_targets(scene, self.selection.single());
                }
                None
            }
            Ok(false) => Some(format!("Removed {name} from the prompt.").into()),
            Err(why) => Some(why.into()),
        };
        cx.notify();
    }

    pub(super) fn remove_last_staged_mention(&mut self, cx: &mut Context<Self>) {
        if self.composer.remove_last_mention() {
            cx.notify();
        }
    }

    pub(super) fn has_mentions(&self) -> bool {
        !self.composer.tokens.is_empty()
    }

    pub(super) fn clear_staged_mentions(&mut self, cx: &mut Context<Self>) {
        if self.composer.clear_mentions() {
            cx.notify();
        }
    }

    pub(super) fn paste_staged_mentions(&mut self, cx: &mut Context<Self>) {
        self.edits.notice = self.paste_mentions_into_terminal(cx).err().map(Into::into);
        cx.notify();
    }

    fn paste_mentions_into_terminal(&mut self, cx: &mut Context<Self>) -> Result<(), &'static str> {
        const NO_LIVE_TERMINAL: &str = "No live terminal to paste into. Mentions were kept.";
        if self.composer.mention_paste.is_some() {
            return Err("Mentions are already being pasted.");
        }
        if self.composer.tokens.is_empty() {
            return Err("No staged mentions to paste.");
        }
        if !self.composer.waiting.is_empty() || !self.composer.composition.is_empty() {
            return Err("Finish the composition or clipboard edit before pasting mentions.");
        }
        let scene = self.scene.as_ref()
            .filter(|scene| !scene.closed && matches!(self.availability, super::Availability::Live))
            .ok_or(NO_LIVE_TERMINAL)?;
        let target = self.composer.mention_target(scene, self.terminals.typing(), self.selection.single())
            .ok_or("No terminal to paste into. Focus a terminal or choose a prompt target.")?
            .to_owned();
        let (link, epoch) = (self.link, scene.epoch);
        let text = self.mentions_text(epoch, &target, &self.composer.tokens, cx);
        let (permit, receipt) = self.composer.track_mention_paste(&target);
        let (written, tab) = (permit.clone(), self.board_tabs.active_key().cloned());
        let pasted = target.clone();
        let prepared = cx.background_executor().spawn(async move { text.await.map(|text| BracketedPaste::new(&text)) });
        cx.spawn(async move |this, cx| {
            let result = smol::future::or(receipt.received(), async {
                let paste = prepared.await?;
                // The write and its receipt get their own deadline once the text is ready.
                let deadline = Instant::now() + MENTION_PASTE_TIMEOUT;
                this.update(cx, |viewer, cx| {
                    if viewer.link != link
                        || !matches!(viewer.availability, super::Availability::Live)
                        || viewer.scene.as_ref().is_none_or(|scene| {
                            scene.closed || scene.epoch != epoch
                                || scene.board != viewer.composer.board.1 || scene.terminal(&target).is_none()
                        })
                        || !viewer.composer.mention_paste.as_ref().is_some_and(|paste| paste.board == viewer.composer.board)
                    {
                        return Err(NO_LIVE_TERMINAL);
                    }
                    viewer.deliver_paste_mentions(target, PendingPaste::new(paste, deadline, permit), deadline, cx)
                }).map_err(|_| NO_LIVE_TERMINAL)??;
                smol::Timer::at(deadline).await;
                Err(MENTION_PASTE_TIMED_OUT)
            }).await;
            let _ = this.update(cx, |viewer, cx| {
                if let Some(tab) = tab.filter(|_| written.begun()) {
                    viewer.terminals.line_filled(&tab, &pasted);
                }
                if let Some(notice) = viewer.composer.land_mention_paste(result) {
                    viewer.edits.notice = Some(notice.into());
                }
                cx.notify();
            });
        }).detach();
        Ok(())
    }

    /// What the agent in `target` reads of the things that `tokens` mention, as the host writes it, or as this
    /// app does if they are whole tiles and the host is too old to.
    fn mentions_text(&self, epoch: u64, target: &str, tokens: &[Staged], cx: &Context<Self>) -> Task<Result<String, &'static str>> {
        let Some(host) = self.host.clone() else { return Task::ready(Err(MENTION_UNREADABLE)) };
        let (caller, tiles) = (target.to_owned(), old_host::whole_tiles(tokens));
        let staged = Value::Array(tokens.iter().map(|token| token.wire(&token.id)).collect());
        cx.spawn(async move |this, cx| {
            let read = async {
                let text = match host.mentions(epoch, staged, caller.clone()).await {
                    Ok(text) => text,
                    Err(TransportError::Server { message, .. }) if message == "unknown method tray.render" => {
                        let tiles = tiles.ok_or(MENTION_HOST_TOO_OLD)?;
                        let block = this.read_with(cx, |viewer, _| {
                            let scene = viewer.scene.as_ref().filter(|scene| scene.epoch == epoch)?;
                            Some(old_host::Block::new(&tiles, scene, &viewer.composer.root, &caller))
                        }).ok().flatten().ok_or(MENTION_UNREADABLE)?;
                        block.text(|id| async { Some(host.note(epoch, id).await.ok()?.markdown) }).await?
                    }
                    Err(TransportError::Server { code, .. }) if code == "refused" => return Err(MENTION_CONTEXT_TOO_LARGE),
                    Err(_) => return Err(MENTION_UNREADABLE),
                };
                // What comes after it, of the prompt or of what the user types, starts on its own line.
                Ok(text + "\n")
            };
            // A request dropped on its deadline before its turn came is never sent.
            let timeout = async { smol::Timer::after(MENTION_READ_TIMEOUT).await; Err(MENTION_READ_TIMED_OUT) };
            smol::future::or(read, timeout).await
        })
    }

    /// The mentions to write into a prompt to a terminal that takes none beside it.
    fn prompt_mentions(&self, call: &Call, cx: &Context<Self>) -> Task<Result<String, &'static str>> {
        let Some(scene) = self.scene.as_ref()
            .filter(|scene| !scene.closed && scene.board == self.composer.board.1 && call.params["board"] == scene.board)
        else {
            return Task::ready(Err("The board changed. Nothing was sent."));
        };
        let target = call.params["target"].as_str().unwrap_or_default();
        self.mentions_text(scene.epoch, target, &call.written, cx)
    }

    pub(super) fn composer_key(
        &mut self,
        stroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.composer.session();
        match self.composer.press(stroke) {
            Pressed::Input => return,
            Pressed::Closed => {
                cx.stop_propagation();
                self.restore_prior();
            }
            Pressed::Send(ticket, calls) => {
                cx.stop_propagation();
                self.pump_composer(ticket, calls, cx);
            }
            Pressed::Paste(id) => {
                cx.stop_propagation();
                self.paste_composer(session, id, window, cx);
            }
            Pressed::Copy(text) => {
                cx.stop_propagation();
                crate::clipboard::write(cx, text).detach();
            }
            Pressed::Cut(text, id) => {
                cx.stop_propagation();
                Self::cut(window, cx, text, move |viewer, back, _, _| {
                    viewer.composer.session() == session
                        && viewer.composer.finish_clipboard(|waiting, draft, keep| {
                            waiting.came(draft, id, back.map(Insert::from_clipboard), keep)
                        })
                });
            }
            Pressed::Handled => cx.stop_propagation(),
        }
        window.notify_text_input_changed(&self.keyboard);
        cx.notify();
    }

    pub(super) fn pump_composer(&mut self, ticket: u64, calls: Vec<Call>, cx: &mut Context<Self>) {
        let Some(link) = self
            .live
            .as_ref()
            .filter(|live| {
                self.host.is_some()
                    && (self.composer.approved.is_none()
                        || (matches!(self.availability, super::Availability::Live)
                            && self.composer.board.0.as_ref() == Some(live.link())))
            })
            .map(|live| live.link().clone())
        else {
            for call in calls {
                self.composer
                    .land(ticket, call.kind, Err(Fault::Unsent));
            }
            return;
        };
        let generation = self.link;
        let (prompt, worker) = easl_desktop::spawn_prompt(link.clone());
        cx.background_executor().spawn(worker).detach();
        cx.spawn(async move |this, cx| {
            let mut pending = std::collections::VecDeque::from(calls);
            while let Some(mut call) = pending.pop_front() {
                let reconcile = matches!(call.kind, CallKind::Reconcile { .. });
                let mut mentions = None;
                if !call.written.is_empty() {
                    let Ok(read) = this.update(cx, |viewer, cx| viewer.prompt_mentions(&call, cx)) else { return };
                    mentions = Some(read.await);
                }
                let Ok((current, preserve_command, unread)) = this.update(cx, |viewer, _| {
                    let current = viewer.link == generation && viewer.host.is_some();
                    let preserve_command = current && viewer.scene.as_ref().is_some_and(|scene| call.writes_managed_command(scene));
                    let mut unread = None;
                    if current && !preserve_command {
                        match mentions {
                            Some(Ok(text)) => viewer.composer.write_mentions(&mut call, text),
                            Some(Err(why)) => unread = Some(why),
                            None => {}
                        }
                    }
                    (current, preserve_command, unread)
                }) else {
                    return;
                };
                let result = if let Some(why) = unread {
                    Err(TransportError::Server { code: "unavailable".into(), message: why.into() })
                } else if current && !preserve_command {
                    prompt
                        .call(
                            format!("composer-{}", composer_rpc()),
                            call.method.to_owned(),
                            call.params,
                            call.timeout,
                        )
                        .await
                } else {
                    Err(TransportError::Unsent)
                };
                let (fault, dead) = match result {
                    _ if preserve_command => (Err(Fault::CommandMentions), false),
                    Ok(value) => (Ok(value), false),
                    Err(TransportError::Server { code, message }) => {
                        (Err(Fault::Refused { code, message }), false)
                    }
                    Err(TransportError::Unconfirmed) => (Err(Fault::Lost), true),
                    Err(_) => (Err(Fault::Unsent), true),
                };
                let Ok(more) = this.update(cx, |viewer, cx| {
                    let old = viewer.composer.phase().cloned();
                    let more = viewer.composer.land(ticket, call.kind, fault);
                    if dead {
                        for unsent in pending.drain(..) {
                            if !matches!(unsent.kind, CallKind::Reconcile { .. }) {
                                viewer
                                    .composer
                                    .land(ticket, unsent.kind, Err(Fault::Unsent));
                            }
                        }
                    }
                    if old.as_ref() != viewer.composer.phase() {
                        cx.notify();
                    }
                    more
                }) else {
                    return;
                };
                if dead {
                    break;
                }
                if reconcile && !more.is_empty() {
                    smol::Timer::after(Duration::from_millis(500)).await;
                }
                pending.extend(more);
            }
            let _ = this.update(cx, |viewer, cx| {
                let old = viewer.composer.phase().cloned();
                viewer.composer.park(ticket, link, generation);
                viewer.resume_prompts(cx);
                if old.as_ref() != viewer.composer.phase() {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn paste_composer(&self, session: u64, id: u64, window: &Window, cx: &mut Context<Self>) {
        let pasted = crate::clipboard::text(cx, session, id);
        cx.spawn_in(window, async move |this, cx| {
            let pasted = pasted.await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.composer.session() == session && viewer.composer.paste_landed(id, pasted)
                {
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

fn composer_rpc() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
#[path = "composer_tests.rs"]
mod tests;
