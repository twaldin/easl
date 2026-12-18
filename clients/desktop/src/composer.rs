//! Native prompt composer: a dock for a multi-line prompt, `@` mentions, per-target history,
//! and delivery receipts that never claim the host took a prompt before it says so.
//!
//! Return and Shift+Return insert a newline. Command+Return or Ctrl+Return sends. Escape leaves
//! the dock and keeps the draft. Up and Down in an empty dock walk that target's sent prompts.

use super::find::rank_query;
use super::{FOOTER, field_frame, heading, input_handler, list_row, no_rows};
use crate::answering::{NOTE_BYTES, Pasted};
use crate::palette::{ACCENT, ERROR, HAIRLINE, INK, MUTED, PANEL, TILE};
use crate::text_input::{
    self, Commit, Composition, Doc, Edit, Heard, Kept, Key, LINES, Paste, TextInput, Waiting,
};
use easl_desktop::{BoardObject, Kind, Link, Scene, TransportError};
use gpui::{Context, Div, Keystroke, MouseButton, Window, div, prelude::*, px, rgb};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

const MARK: char = '\u{FFFC}';
const HISTORY_LIMIT: usize = 100;
const PICKER_ROWS: usize = 8;
const EPOCH_TIMEOUT: Duration = Duration::from_secs(10);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(30);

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
            object.image_path.clone().unwrap_or_default()
        };
        Self {
            id: object.id.clone(),
            kind: object.kind.as_str().to_owned(),
            title: object.own_title().unwrap_or("").to_owned(),
            path,
            excerpt: excerpt_of(excerpt),
            terminal: object.kind == Kind::Terminal,
            agent: object.kind == Kind::Terminal && object.model().is_some(),
            x: object.frame.x,
            y: object.frame.y,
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

    fn rest(&self) -> String {
        format!(
            "{}\n{}\n{}\n{}",
            self.kind, self.id, self.path, self.excerpt
        )
    }
}

pub(super) fn items(scene: &Scene) -> Vec<Item> {
    scene
        .on_board()
        .filter(|object| !object.archived())
        .map(Item::from)
        .collect()
}

/// A staged `@` mention. `staged_at` is RFC 3339, which easld accepts beside API seconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Staged {
    pub id: String,
    pub object: String,
    pub kind: String,
    pub title: String,
    pub label: String,
    pub location: String,
    pub excerpt: String,
    pub staged_at: String,
    pub edited: bool,
    pub terminal: bool,
}

impl Staged {
    fn wire(&self, id: &str) -> Value {
        json!({
            "id": id,
            "target": {"kind": "object", "object": self.object},
            "label": self.label,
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

type BoardScope = (Option<Link>, String);

#[derive(Clone, Debug)]
struct Draft {
    input: TextInput,
    tokens: Vec<Staged>,
    restored: Vec<Restored>,
}

#[derive(Clone, Debug)]
struct Restored {
    batch: u64,
    bytes: Range<usize>,
    untouched: bool,
}

struct Restoring {
    saved: Saved,
    batch: Option<u64>,
}

impl Default for Draft {
    fn default() -> Self {
        Self {
            input: TextInput::new(String::new(), LINES),
            tokens: Vec::new(),
            restored: Vec::new(),
        }
    }
}

impl Draft {
    fn prepend(&mut self, Restoring { mut saved, batch }: Restoring) {
        if batch.is_none() {
            // Clipboard rollback can restore a chip before its sibling return is applied.
            saved.tokens.retain(|token| !self.tokens.iter().any(|kept| kept.id == token.id));
            if saved.tokens.is_empty() {
                return;
            }
            saved.text.extend(std::iter::repeat_n(MARK, saved.tokens.len()));
        } else if !saved.tokens.is_empty() {
            for index in (0..self.tokens.len()).rev() {
                if saved.tokens.iter().any(|token| token.id == self.tokens[index].id) {
                    let bytes = chip_range(self.input.text(), index).expect("chip in draft");
                    self.remove(bytes);
                }
            }
        }
        let prior = self.input.len();
        if prior != 0 {
            saved.text.push(' ');
        }
        let len = saved.text.len();
        self.input.replace_preserving_view(0..0, &saved.text);
        self.tokens.splice(..0, saved.tokens);
        for restored in &mut self.restored {
            // A chip returned before a whole restoration leaves no trailing space after Retry.
            let separator = usize::from(batch.is_none() && restored.bytes == (0..prior));
            restored.bytes.start += len - separator;
            restored.bytes.end += len;
        }
        if let Some(batch) = batch {
            self.restored.push(Restored { batch, bytes: 0..len, untouched: true });
        }
    }

    fn consume(&mut self, batch: u64) {
        if let Some(index) = self.restored.iter().position(|restored| restored.batch == batch) {
            let restored = self.restored.swap_remove(index);
            self.remove(restored.bytes);
        }
    }

    fn remove(&mut self, bytes: Range<usize>) {
        self.input.replace_preserving_view(bytes.clone(), "");
        self.remove_metadata(bytes, false);
    }

    fn remove_metadata(&mut self, bytes: Range<usize>, edited: bool) {
        if !self.tokens.is_empty() {
            let text = self.input.text();
            let first = marks_in(&text[..bytes.start]);
            let removed = self.tokens.len() - marks_in(text);
            self.tokens.drain(first..first + removed);
        }
        self.restored.retain_mut(|restored| {
            restored.untouched &= !edited;
            if bytes.end <= restored.bytes.start {
                restored.bytes.start -= bytes.len();
                restored.bytes.end -= bytes.len();
                true
            } else {
                bytes.start >= restored.bytes.end
            }
        });
    }
}

#[derive(Clone)]
enum Insert {
    Text(String),
    Chip(Box<Staged>),
}

impl Paste for Insert {
    fn text(&self) -> &str {
        match self {
            Self::Text(text) => text,
            Self::Chip(_) => "\u{FFFC}",
        }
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

    fn removed(&mut self, range: Range<usize>) {
        self.remove_metadata(range, true);
    }

    fn inserted(&mut self, at: usize, len: usize, paste: Option<&Insert>) {
        self.restored.retain_mut(|restored| {
            restored.untouched = false;
            if at <= restored.bytes.start {
                restored.bytes.start += len;
                restored.bytes.end += len;
                true
            } else {
                at >= restored.bytes.end
            }
        });
        if let Some(Insert::Chip(token)) = paste {
            let index = marks_in(&self.input.text()[..at]);
            self.tokens.insert(index, (**token).clone());
        }
    }
}

/// What Send froze. Later edits, target changes, and board switches do not rewrite it.
#[derive(Clone, Debug)]
struct Approved {
    targets: Vec<String>,
    created_at: String,
}

struct Submission {
    id: u64,
    draft: Rc<Saved>,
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
    batch: u64,
    phase: Phase,
    retry: Option<Retry>,
    dismissed: bool,
}

struct Retry {
    draft: Rc<Saved>,
    targets: Vec<String>,
}

#[derive(Clone, Debug)]
enum TargetState {
    Sending,
    Checking,
    Delivered { receipt: String },
    NotDelivered { detail: String },
    Unknown,
    LegacyLost,
    Unsent,
}

#[derive(Clone, Debug)]
struct Inflight {
    submission: Option<String>,
    target: String,
    params: Option<Value>,
    state: TargetState,
}

/// A receipt query waiting for the next live connection to the same host. Not a resend.
struct Resume {
    host: Link,
    generation: u64,
    inflight: Vec<Inflight>,
    submitted: Submission,
}

#[derive(Default)]
struct BoardMemory {
    draft: Draft,
    targets: Vec<String>,
    targets_chosen: bool,
    history: HashMap<String, Vec<Saved>>,
    last_agent: Option<String>,
    last_terminal: Option<String>,
}

pub(super) struct Composer {
    input: TextInput,
    waiting: Waiting<Draft>,
    composition: Composition,
    tokens: Vec<Staged>,
    restored: Vec<Restored>,
    focused: bool,
    board: BoardScope,
    root: String,
    viewer: String,
    items: Vec<Item>,
    targets: Vec<String>,
    /// False until the user picks targets, including an explicit empty selection.
    targets_chosen: bool,
    last_agent: Option<String>,
    last_terminal: Option<String>,
    history: HashMap<String, Vec<Saved>>,
    boards: HashMap<BoardScope, BoardMemory>,
    /// None: the live draft. Some: index into the primary target's history, newest last.
    recall: Option<usize>,
    live: Option<Draft>,
    picker: bool,
    picker_at: usize,
    matches: Vec<usize>,
    cursor: usize,
    target_menu: bool,
    menu_cursor: usize,
    status: HashMap<BoardScope, Status>,
    notice: Option<String>,
    inflight: Vec<Inflight>,
    submitted: Option<Submission>,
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
    pub(super) fn new() -> Self {
        Self::with_clock(None)
    }

    /// `clock` pins every stamp. Production uses [`Self::new`], which reads the wall clock.
    #[cfg(test)]
    pub(super) fn at(clock: i64) -> Self {
        Self::with_clock(Some(clock))
    }

    fn with_clock(clock: Option<i64>) -> Self {
        Self {
            input: TextInput::new(String::new(), LINES),
            waiting: Waiting::default(),
            composition: Composition::default(),
            tokens: Vec::new(),
            restored: Vec::new(),
            focused: false,
            board: BoardScope::default(),
            root: String::new(),
            viewer: window_id(),
            items: Vec::new(),
            targets: Vec::new(),
            targets_chosen: false,
            last_agent: None,
            last_terminal: None,
            history: HashMap::new(),
            boards: HashMap::new(),
            recall: None,
            live: None,
            picker: false,
            picker_at: 0,
            matches: Vec::new(),
            cursor: 0,
            target_menu: false,
            menu_cursor: 0,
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

    #[cfg(test)]
    pub(super) fn picker_open(&self) -> bool {
        self.picker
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
        self.composition.unmark();
        self.flush_restored();
        self.picker = false;
        self.target_menu = false;
    }

    pub(super) fn sync_scene(
        &mut self,
        scene: &Scene,
        selected: Option<&str>,
        host: Option<&Link>,
    ) {
        self.switch_scope(&scene.board, &scene.root, host);
        if self.focused {
            self.install_items(items(scene), selected);
        } else {
            self.drop_gone(scene);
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
        self.target_menu = false;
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
            self.targets = choose_targets(
                &self.items,
                selected,
                self.last_agent.as_deref(),
                self.last_terminal.as_deref(),
            );
            self.remember_targets();
            if self
                .notice
                .as_deref()
                .is_some_and(|notice| notice.contains("No terminal"))
            {
                self.notice = None;
            }
        }
        self.refilter();
    }

    pub(super) fn toggle_target(&mut self, id: &str) {
        if self.recall.is_some() {
            self.restore_live();
        }
        self.allow_fresh_send();
        self.targets_chosen = true;
        if let Some(index) = self.targets.iter().position(|target| target == id) {
            self.targets.remove(index);
        } else if self.items.iter().any(|item| item.terminal && item.id == id) {
            self.targets.push(id.to_owned());
        }
        self.remember_targets();
    }

    #[cfg(test)]
    pub(super) fn set_targets(&mut self, ids: &[&str]) {
        if self.recall.is_some() {
            self.restore_live();
        }
        self.allow_fresh_send();
        self.targets_chosen = true;
        self.targets = ids
            .iter()
            .filter(|id| self.items.iter().any(|item| item.terminal && item.id == **id))
            .map(|id| (*id).to_owned())
            .collect();
        self.remember_targets();
    }

    pub(super) fn remove_mention(&mut self, index: usize) {
        if !self.composition.is_empty() {
            return;
        }
        self.remove_token(index);
        self.after_edit();
    }

    pub(super) fn commit_text(&mut self, range: Option<std::ops::Range<usize>>, text: &str) -> bool {
        let commit = self.composition.commit(&self.input, range, text);
        let changed = self.take(commit);
        self.flush_restored() || changed
    }

    pub(super) fn compose(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        selected: Option<std::ops::Range<usize>>,
    ) -> bool {
        let changed = self.composition.mark(&self.input, range, text, selected, cfg!(target_os = "macos"));
        self.flush_restored() || changed
    }

    pub(super) fn uncompose(&mut self, accept: bool) -> bool {
        let changed = if accept {
            let commit = self.composition.accept(&self.input);
            self.take(commit)
        } else {
            self.composition.unmark()
        };
        self.flush_restored() || changed
    }

    fn paste_landed(&mut self, id: u64, pasted: Option<Pasted>) -> bool {
        self.finish_clipboard(|waiting, draft, keep| match pasted {
            Some(paste) if paste.len() > NOTE_BYTES => {
                waiting.too_long(draft, id, paste.size(), keep)
            }
            Some(paste) => {
                let text = paste.into_text();
                let text = match scrub_marks(&text) {
                    std::borrow::Cow::Borrowed(_) => text,
                    std::borrow::Cow::Owned(text) => text,
                };
                waiting.came(draft, id, Some(Insert::Text(text)), keep)
            }
            None => waiting.came(draft, id, None, keep),
        })
    }

    fn finish_clipboard(
        &mut self,
        answer: impl FnOnce(&mut Waiting<Draft>, &mut Draft, &mut [Kept]) -> Option<Heard>,
    ) -> bool {
        let mut keep = self.composition.held();
        let Some(heard) = self.edit_draft(|waiting, draft| answer(waiting, draft, keep.as_mut_slice()))
        else {
            return false;
        };
        let moved = self.composition.moved(&self.input, keep);
        if heard.changed {
            self.after_edit();
        }
        let restored = self.flush_restored();
        if let Some(size) = heard.refused {
            self.notice = Some(format!("Paste too large ({size}). The draft was kept."));
            return true;
        }
        heard.changed || moved || restored
    }

    /// The prompt as the host matches it: each token is `[n]` in order, trimmed.
    #[cfg(test)]
    pub(super) fn prompt_text(&self) -> String {
        numbered(self.input.text())
    }

    /// The `<canvas-mentions>` block the drain builds from these staged mentions.
    #[cfg(test)]
    pub(super) fn mention_block(&self) -> String {
        mention_block(
            &self.board.1,
            &self.root,
            self.targets.first(),
            &self.tokens,
        )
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
                self.composition.unmark();
                self.flush_restored();
                return Pressed::Handled;
            }
            if self.picker {
                self.picker = false;
                return Pressed::Handled;
            }
            if self.target_menu {
                self.target_menu = false;
                return Pressed::Handled;
            }
            self.close();
            return Pressed::Closed;
        }
        if self.target_menu && plain && !mods.platform && !mods.control {
            match key {
                "up" | "down" => {
                    self.step_menu(key == "up");
                    return Pressed::Handled;
                }
                "enter" => {
                    self.target_menu = false;
                    return Pressed::Handled;
                }
                "space" => {
                    if let Some(id) = self.menu_id().map(str::to_owned) {
                        self.toggle_target(&id);
                    }
                    return Pressed::Handled;
                }
                _ => {}
            }
        }
        if self.picker && plain && !mods.platform && !mods.control && matches!(key, "up" | "down") {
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
            if self.picker && !mods.shift && !self.matches.is_empty() {
                self.stage_cursor();
                return Pressed::Handled;
            }
            self.insert("\n");
            return Pressed::Handled;
        }
        if matches!(key, "up" | "down")
            && plain
            && !mods.platform
            && !mods.control
            && self.composition.is_empty()
            && self.waiting.is_empty()
            && !self.picker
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
                if !canceled_mark && self.edit_draft(|waiting, draft| waiting.edit(draft, edit)) {
                    self.after_edit();
                } else {
                    self.flush_restored();
                    self.sync_picker();
                }
                Pressed::Handled
            }
            Some(Key::Kept) => Pressed::Handled,
            Some(Key::Paste) => {
                self.composition.unmark();
                let id = self.edit_draft(Waiting::paste);
                self.after_edit();
                Pressed::Paste(id)
            }
            Some(Key::Copy) => Pressed::Copy(self.input.selected().to_owned()),
            Some(Key::Cut) => {
                self.composition.unmark();
                let cut = self.input.selected().to_owned();
                let id = self.edit_draft(Waiting::cut);
                self.after_edit();
                Pressed::Cut(cut, id)
            }
            None if mods.control || mods.platform || mods.function => Pressed::Handled,
            None => Pressed::Input,
        }
    }

    /// Start a send. The approved text, chips, targets, host generation, and board are frozen
    /// here. An epoch probe does not re-read them.
    pub(super) fn begin(&mut self) -> Result<(u64, Vec<Call>), ()> {
        self.ready_to_send()?;
        if self.recall.is_none() && self.restored.iter().any(|restored| restored.untouched) {
            if let Some(status) = self.status.get(&self.board)
                && status.retry.is_some() && matches!(status.phase, Phase::NotDelivered { .. })
                && self.restored.iter().any(|restored| {
                    restored.untouched && restored.batch == status.batch
                })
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
        if self.targets.is_empty() {
            self.notice = Some("No terminal to send to. The draft was kept.".into());
            return Err(());
        }
        if self.input.text().trim().is_empty() {
            self.notice = Some("Nothing to send.".into());
            return Err(());
        }
        self.picker = false;
        self.target_menu = false;
        let draft = self.take_draft();
        let draft = Saved {
            text: draft.input.into_text(),
            tokens: draft.tokens,
            board: self.board.clone(),
        };
        if self.recall.is_some() {
            self.restore_live();
        }
        Ok(self.start(Rc::new(draft), self.targets.clone()))
    }

    fn ready_to_send(&mut self) -> Result<(), ()> {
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

    fn start(&mut self, draft: Rc<Saved>, targets: Vec<String>) -> (u64, Vec<Call>) {
        self.ticket += 1;
        self.status.insert(draft.board.clone(), Status {
            batch: self.ticket,
            phase: Phase::Sending,
            retry: None,
            dismissed: false,
        });
        self.notice = None;
        self.approved = Some(Approved {
            targets,
            created_at: rfc3339(self.now()),
        });
        self.submitted = Some(Submission { id: self.ticket, draft, restored: false });
        (
            self.ticket,
            vec![Call {
                kind: CallKind::Epoch,
                method: "agent.prompt_epoch",
                params: json!({}),
                timeout: EPOCH_TIMEOUT,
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
        let status = self.status.get_mut(&self.board).expect("status for this board");
        let batch = status.batch;
        let Retry { draft, targets } = status.retry.take().expect("retry for this board");
        if let Some(live) = &mut self.live {
            live.consume(batch);
        } else {
            self.edit_draft(|_, draft| draft.consume(batch));
            self.sync_picker();
        }
        Ok(self.start(draft, targets))
    }

    pub(super) fn clear_status(&mut self) {
        if let Some(status) = self.status.get_mut(&self.board) {
            status.dismissed = true;
        }
        self.notice = None;
    }

    pub(super) fn render(&self, drawer_width: f32, cx: &Context<super::Viewer>) -> Div {
        let title = self.target_label();
        let mut panel = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(HAIRLINE))
            .bg(rgb(PANEL));
        if let Some(banner) = self.banner() {
            panel = panel.child(self.banner_row(banner, cx));
        }
        panel = panel.child(
            heading(
                div()
                    .text_size(px(13.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child("Prompt"),
                if cfg!(target_os = "macos") {
                    "⌘↩ sends · Esc keeps the draft"
                } else {
                    "Ctrl+Enter sends · Esc keeps the draft"
                },
            )
            .child(
                div()
                    .id("composer-targets")
                    .flex_none()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(if self.targets.is_empty() { ERROR } else { HAIRLINE }))
                    .text_size(px(12.))
                    .text_color(rgb(if self.targets.is_empty() { ERROR } else { INK }))
                    .cursor_pointer()
                    .child(title)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|viewer, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if event.click_count == 1 {
                                if !viewer.composer.focused() {
                                    viewer.focus_composer(window, cx);
                                }
                                viewer.composer.target_menu = !viewer.composer.target_menu;
                                viewer.composer.picker = false;
                                cx.notify();
                            }
                        }),
                    ),
            ),
        );
        if self.target_menu {
            panel = panel.child(self.target_rows(cx));
        }
        if self.focused && self.targets.is_empty() && self.items.iter().all(|item| !item.terminal) {
            panel = panel.child(no_rows(
                "No terminal on this board. The draft stays here until one is open.".into(),
            ));
        }
        if !self.tokens.is_empty() {
            panel = panel.child(self.chips(cx));
        }
        let field = field_frame(self.focused)
            .h(px(if self.focused { 120. } else { 32. }))
            .items_start()
            .py_1()
            .child(text_input::render(
                &self.input,
                self.composition.composing(),
                self.focused,
                "Write a prompt. @ mentions a tile.",
            ))
            .when(self.focused, |field| field.child(input_handler(cx)));
        panel = panel.child(field);
        if self.picker {
            panel = panel.child(self.picker_rows(cx));
        }
        div()
            .absolute()
            .bottom(px(FOOTER as f32))
            .left_0()
            .right(px(drawer_width))
            .px_3()
            .pb_2()
            .child(panel)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count == 1 && !viewer.composer.focused {
                        viewer.focus_composer(window, cx);
                    }
                }),
            )
    }

    fn banner(&self) -> Option<String> {
        let phase = self.phase().map(|phase| match phase {
            Phase::Sending => "Sending…".into(),
            Phase::Checking => "Delivery unknown, checking…".into(),
            Phase::Delivered { receipt, legacy: true } => {
                format!("Delivered ({receipt}). This host cannot reconcile a lost reply.")
            }
            Phase::Delivered { receipt, legacy: false } => format!("Delivered ({receipt})"),
            Phase::NotDelivered { detail } => format!("Not delivered. {detail}"),
            Phase::Unconfirmed { detail, .. } => detail.clone(),
        });
        match (&self.notice, phase) {
            (Some(notice), Some(phase)) => Some(format!("{notice} {phase}")),
            (Some(notice), None) => Some(notice.clone()),
            (None, phase) => phase,
        }
    }

    fn banner_row(&self, text: String, cx: &Context<super::Viewer>) -> Div {
        let mut row = div()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(12.))
            .text_color(rgb(if self.notice.is_none() && matches!(self.phase(), Some(Phase::Delivered { .. })) {
                ACCENT
            } else {
                ERROR
            }))
            .child(div().flex_1().child(text));
        if self.phase().is_some() && self.can_retry() {
            let board = self.board.clone();
            row = row.child(action_button("Retry", cx, move |viewer, cx| {
                if viewer.composer.board == board && viewer.inspector.is_none()
                    && let Ok((ticket, calls)) = viewer.composer.retry()
                {
                    viewer.pump_composer(ticket, calls, cx);
                }
                cx.notify();
            }));
        }
        if self.phase().is_some() || self.notice.is_some() {
            row = row.child(action_button("Clear", cx, |viewer, cx| {
                viewer.composer.clear_status();
                cx.notify();
            }));
        }
        row
    }

    fn chips(&self, cx: &Context<super::Viewer>) -> Div {
        let mut row = div().flex().flex_wrap().gap_1();
        for (index, token) in self.tokens.iter().enumerate() {
            let detail = if token.excerpt.is_empty() {
                token.location.clone()
            } else {
                format!("{} · {}", token.location, token.excerpt)
            };
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py(px(2.))
                    .rounded(px(6.))
                    .bg(rgb(TILE))
                    .border_1()
                    .border_color(rgb(HAIRLINE))
                    .text_size(px(11.))
                    .child(token.label.clone())
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .child(clip(&detail, 48)),
                    )
                    .child(
                        div()
                            .id(("composer-chip", index))
                            .cursor_pointer()
                            .text_color(rgb(MUTED))
                            .child("×")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |viewer, _: &gpui::MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    viewer.composer.remove_mention(index);
                                    cx.notify();
                                }),
                            ),
                    ),
            );
        }
        row
    }

    fn picker_rows(&self, cx: &Context<super::Viewer>) -> Div {
        if self.matches.is_empty() {
            return no_rows("No matching tile.".into());
        }
        let mut col = div().flex().flex_col().gap_1();
        for (row, &index) in self.matches.iter().enumerate().take(PICKER_ROWS) {
            let item = &self.items[index];
            let cursor = row == self.cursor;
            col = col.child(
                list_row(cursor)
                    .id(("composer-mention", row))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |viewer, event: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if event.click_count == 1 {
                                viewer.composer.cursor = row;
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
                                    .text_size(px(13.))
                                    .child(if item.title.is_empty() {
                                        item.id.clone()
                                    } else {
                                        item.title.clone()
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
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
        col
    }

    fn target_rows(&self, cx: &Context<super::Viewer>) -> Div {
        let terminals: Vec<_> = self.items.iter().filter(|item| item.terminal).collect();
        if terminals.is_empty() {
            return no_rows("No terminal on this board.".into());
        }
        let mut col = div().flex().flex_col().gap_1();
        for (row, item) in terminals.iter().enumerate() {
            let on = self.targets.iter().any(|id| id == &item.id);
            let id = item.id.clone();
            col = col.child(
                list_row(row == self.menu_cursor)
                    .id(("composer-target", row))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |viewer, event: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if event.click_count == 1 {
                                viewer.composer.menu_cursor = row;
                                viewer.composer.toggle_target(&id);
                                cx.notify();
                            }
                        }),
                    )
                    .child(if on { "✓" } else { " " })
                    .child(item.label())
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(item.id.clone()),
                    ),
            );
        }
        col
    }

    fn target_label(&self) -> String {
        match self.targets.as_slice() {
            [] => "No target".into(),
            [one] => self
                .items
                .iter()
                .find(|item| item.id == *one)
                .map(Item::label)
                .unwrap_or_else(|| one.clone()),
            many => format!("{} terminals", many.len()),
        }
    }

    fn take(&mut self, commit: Commit) -> bool {
        let Commit::Type(at, text) = commit else {
            return commit == Commit::Kept(true);
        };
        let text = scrub_marks(&text);
        let changed = self
            .edit_draft(|waiting, draft| waiting.type_text(draft, at, &text))
            .unwrap_or(false);
        if changed {
            self.after_edit();
        }
        changed
    }

    fn insert(&mut self, text: &str) {
        self.composition.unmark();
        self.exit_recall();
        self.edit_draft(|waiting, draft| waiting.type_text(draft, None, text));
        self.after_edit();
    }

    fn after_edit(&mut self) {
        self.exit_recall();
        self.flush_restored();
        self.sync_picker();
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
            restored: std::mem::take(&mut self.restored),
        }
    }

    fn put_draft(&mut self, draft: Draft) {
        self.input = draft.input;
        self.tokens = draft.tokens;
        self.restored = draft.restored;
    }

    fn allow_fresh_send(&mut self) {
        let restored = self.live.as_mut().map_or(&mut self.restored, |live| &mut live.restored);
        for restoration in restored {
            restoration.untouched = false;
        }
    }

    fn sync_picker(&mut self) {
        let Some((at, query)) = mention_query(self.input.text(), self.input.caret()) else {
            self.picker = false;
            self.matches.clear();
            return;
        };
        self.picker = true;
        self.picker_at = at;
        self.target_menu = false;
        let mut ranked: Vec<(u8, usize, f64, f64)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                let rank = rank_query(&item.title, &item.rest(), &query)?;
                Some((rank, index, item.y, item.x))
            })
            .collect();
        ranked.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(a.2.total_cmp(&b.2))
                .then(a.3.total_cmp(&b.3))
        });
        self.matches = ranked.into_iter().take(50).map(|(_, index, _, _)| index).collect();
        if self.cursor >= self.matches.len() {
            self.cursor = 0;
        }
    }

    fn stage_cursor(&mut self) {
        if !self.composition.is_empty() || !self.waiting.is_empty() {
            return;
        }
        let Some(&index) = self.matches.get(self.cursor) else {
            return;
        };
        let item = self.items[index].clone();
        if let Some(existing) = self.tokens.iter().position(|token| token.object == item.id) {
            self.delete_query();
            self.remove_token(existing);
            self.after_edit();
            self.picker = false;
            return;
        }
        let staged = Staged {
            id: format!("men_{:08x}", self.fresh()),
            object: item.id.clone(),
            kind: item.kind.clone(),
            title: item.title.clone(),
            label: item.label(),
            location: item.location(),
            excerpt: item.excerpt.clone(),
            staged_at: rfc3339(self.now()),
            edited: false,
            terminal: item.terminal,
        };
        let caret = self.input.caret();
        let at = self.picker_at.min(caret);
        self.input.select(at..caret);
        self.edit_draft(|waiting, draft| {
            waiting.insert_paste(draft, Insert::Chip(Box::new(staged)))
        });
        self.after_edit();
        self.picker = false;
    }

    fn delete_query(&mut self) {
        let caret = self.input.caret();
        let at = self.picker_at.min(caret);
        if at < caret {
            self.input.select(at..caret);
            self.edit_draft(|waiting, draft| waiting.type_text(draft, None, ""));
        }
    }

    fn remove_token(&mut self, index: usize) {
        if let Some(bytes) = chip_range(self.input.text(), index) {
            self.edit_draft(|waiting, draft| waiting.type_text(draft, Some(Kept::new(bytes)), ""));
        }
    }

    fn history_nav(&self) -> bool {
        self.recall.is_some() || (self.input.text().trim().is_empty() && self.tokens.is_empty())
    }

    fn recall_older(&mut self) {
        let len = self.primary_history().len();
        if len == 0 {
            return;
        }
        if self.recall.is_none() {
            self.live = Some(self.take_draft());
        }
        let next = self.recall.map_or(len - 1, |index| index.saturating_sub(1));
        self.show_recall(next);
    }

    fn recall_newer(&mut self) {
        let Some(index) = self.recall else {
            return;
        };
        let len = self.primary_history().len();
        if index + 1 >= len {
            self.restore_live();
        } else {
            self.show_recall(index + 1);
        }
    }

    fn show_recall(&mut self, index: usize) {
        let Some(saved) = self.primary_history().get(index).cloned() else {
            return;
        };
        self.recall = Some(index);
        self.apply_saved(&saved);
    }

    fn restore_live(&mut self) {
        let draft = self.live.take().unwrap_or_default();
        self.put_draft(draft);
        self.recall = None;
    }

    fn exit_recall(&mut self) {
        if self.recall.take().is_some() {
            self.live = None;
        }
    }

    fn apply_saved(&mut self, saved: &Saved) {
        self.input.set(saved.text.clone());
        self.tokens.clone_from(&saved.tokens);
        self.restored.clear();
    }

    fn primary_history(&self) -> &[Saved] {
        self.history
            .get(self.targets.first().map(String::as_str).unwrap_or(""))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn record_delivery(&mut self, index: usize) {
        let Some(submitted) = &self.submitted else { return };
        let saved = submitted.draft.as_ref();
        let target = &self.inflight[index].target;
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
        if history.last() != Some(saved) {
            if history.len() == HISTORY_LIMIT {
                history.remove(0);
            }
            history.push(saved.clone());
        }
    }

    fn release_refused_chips(&mut self, index: usize) {
        let target = &self.inflight[index];
        let params = target.params.as_ref().expect("unsettled prompt");
        if let Some(staged) = params["staged"].as_array() {
            self.holds.retain_mut(|hold| {
                if target.target == hold.terminal {
                    hold.tokens.retain(|(id, _)| {
                        !staged.iter().any(|item| item["id"].as_str() == Some(id))
                    });
                }
                !hold.tokens.is_empty()
            });
        }
    }

    fn dispatch_calls(&mut self, epoch: Option<&str>) -> Vec<Call> {
        let Some(approved) = self.approved.take() else {
            return Vec::new();
        };
        let saved = &self.submitted.as_ref().expect("approved draft").draft;
        let text = numbered(&saved.text);
        let mut calls = Vec::with_capacity(approved.targets.len());
        for target in approved.targets {
            let submission = epoch.map(|_| submission_id());
            let staged = saved
                .tokens
                .iter()
                .map(|token| {
                    let id = format!("men_{}", unique_tail());
                    (id, token.clone())
                })
                .collect::<Vec<_>>();
            let mut params = prompt_params(
                &target,
                &text,
                &staged,
                &self.viewer,
                epoch,
                submission.as_deref(),
                &approved.created_at,
            );
            params["board"] = json!(saved.board.1);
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
                target,
                params: Some(params.clone()),
                state: TargetState::Sending,
            });
            calls.push(Call {
                kind: CallKind::Prompt { submission },
                method: "agent.prompt",
                params,
                timeout: PROMPT_TIMEOUT,
            });
        }
        calls
    }

    fn land_epoch(&mut self, result: Result<Value, Fault>) -> Vec<Call> {
        match result {
            Ok(value) => {
                let epoch = value.get("promptEpoch").and_then(Value::as_str).unwrap_or("");
                if epoch.is_empty() || epoch.chars().count() > 80 {
                    self.fail_before_dispatch(
                        "Update easl before sending prompts safely (agent.prompt was not sent).",
                    );
                    return Vec::new();
                }
                self.dispatch_calls(Some(epoch))
            }
            Err(Fault::Refused { code, message }) if missing_epoch(&code, &message) => {
                self.dispatch_calls(None)
            }
            Err(Fault::Unsent) => {
                self.fail_before_dispatch("Not connected. The prompt was not sent.");
                Vec::new()
            }
            Err(Fault::Lost) | Err(Fault::Refused { .. }) => {
                self.fail_before_dispatch(
                    "Could not confirm safe prompt delivery (agent.prompt was not sent).",
                );
                Vec::new()
            }
        }
    }

    fn land_prompt(&mut self, submission: Option<String>, result: Result<Value, Fault>) -> Option<Call> {
        let index = self.inflight_index(submission.as_deref())?;
        match result {
            Ok(value) => return self.settle_value(index, &value, false),
            Err(Fault::Unsent) => {
                self.inflight[index].state = TargetState::Unsent;
                self.release_refused_chips(index);
            }
            Err(Fault::Lost) => {
                if self.inflight[index].submission.is_some() {
                    self.inflight[index].state = TargetState::Checking;
                    self.checking_phase();
                    return self.reconcile_call(index);
                }
                self.inflight[index].state = TargetState::LegacyLost;
            }
            Err(Fault::Refused { code, message }) => {
                let detail = if code == "invalid_params" && message.starts_with("unknown param board") {
                    "Update the host to send prompts to an exact board and terminal. Nothing was sent.".into()
                } else {
                    format!("{code}: {message}")
                };
                self.inflight[index].state = TargetState::NotDelivered { detail };
                self.release_refused_chips(index);
            }
        }
        self.finish_batch(false);
        None
    }

    fn land_reconcile(&mut self, submission: &str, result: Result<Value, Fault>) -> Option<Call> {
        let index = self.inflight_index(Some(submission))?;
        match result {
            Ok(value) => self.settle_value(index, &value, true),
            Err(Fault::Lost) | Err(Fault::Unsent) => {
                self.checking_phase();
                self.reconcile_call(index)
            }
            Err(Fault::Refused { .. }) => {
                self.inflight[index].state = TargetState::Unknown;
                self.finish_batch(false);
                None
            }
        }
    }

    fn settle_value(&mut self, index: usize, value: &Value, reconcile: bool) -> Option<Call> {
        match value.get("delivery").and_then(Value::as_str) {
            Some("typed" | "message") => {
                let message = value.get("message").and_then(Value::as_str).unwrap_or("");
                let receipt = if message.is_empty() {
                    self.inflight[index]
                        .submission
                        .clone()
                        .unwrap_or_else(|| {
                            value
                                .get("delivery")
                                .and_then(Value::as_str)
                                .unwrap_or("typed")
                                .to_owned()
                        })
                } else {
                    message.to_owned()
                };
                if !matches!(self.inflight[index].state, TargetState::Delivered { .. }) {
                    self.executions += 1;
                    self.record_delivery(index);
                }
                self.inflight[index].state = TargetState::Delivered { receipt };
                self.finish_batch(false);
                None
            }
            Some("not-delivered") => {
                let detail = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("The host confirmed this prompt was not delivered.")
                    .to_owned();
                self.inflight[index].state = TargetState::NotDelivered { detail };
                self.release_refused_chips(index);
                self.finish_batch(false);
                None
            }
            Some("pending") if reconcile => {
                self.inflight[index].state = TargetState::Checking;
                self.checking_phase();
                self.reconcile_call(index)
            }
            Some("unknown") => {
                self.inflight[index].state = TargetState::Unknown;
                self.finish_batch(false);
                None
            }
            _ if reconcile => {
                self.inflight[index].state = TargetState::Unknown;
                self.finish_batch(false);
                None
            }
            _ => {
                // A result with no confirmed delivery is not a delivery. Reconcile if we can.
                if self.inflight[index].submission.is_some() {
                    self.inflight[index].state = TargetState::Checking;
                    self.checking_phase();
                    self.reconcile_call(index)
                } else {
                    self.inflight[index].state = TargetState::Unknown;
                    self.finish_batch(false);
                    None
                }
            }
        }
    }

    fn reconcile_call(&self, index: usize) -> Option<Call> {
        let inflight = self.inflight.get(index)?;
        let submission = inflight.submission.clone()?;
        let mut params = inflight.params.as_ref()?.clone();
        params["reconcile"] = json!(true);
        Some(Call {
            kind: CallKind::Reconcile { submission },
            method: "agent.prompt",
            params,
            timeout: PROMPT_TIMEOUT,
        })
    }

    fn inflight_index(&self, submission: Option<&str>) -> Option<usize> {
        if let Some(submission) = submission {
            return self
                .inflight
                .iter()
                .position(|inflight| {
                    inflight.params.is_some() && inflight.submission.as_deref() == Some(submission)
                });
        }
        self.inflight.iter().position(|inflight| {
            inflight.submission.is_none() && matches!(inflight.state, TargetState::Sending)
        })
    }

    fn checking_phase(&mut self) {
        let submitted = self.submitted.as_ref().expect("in-flight draft");
        let detail = failures(&self.inflight);
        let phase = if detail.is_empty() {
            if self.inflight.iter().any(needs_reconcile) { Phase::Checking } else { Phase::Sending }
        } else {
            Phase::NotDelivered { detail: format!("{detail}. Still checking other targets.") }
        };
        self.report(submitted.id, submitted.draft.board.clone(), phase, None);
    }

    fn finish_batch(&mut self, parking: bool) {
        for target in &mut self.inflight {
            if !matches!(target.state, TargetState::Sending) && !needs_reconcile(target) {
                target.params = None;
            }
        }
        if !parking && self.inflight.iter().any(|target| {
            matches!(target.state, TargetState::Sending | TargetState::Checking)
        }) {
            self.checking_phase();
            return;
        }
        let submitted = self.submitted.as_ref().expect("in-flight draft");
        let (batch, board) = (submitted.id, submitted.draft.board.clone());
        let refused: Vec<_> = self.inflight.iter()
            .filter(|target| matches!(target.state, TargetState::NotDelivered { .. } | TargetState::Unsent))
            .map(|target| target.target.clone())
            .collect();
        let legacy_lost: Vec<_> = self.inflight.iter()
            .filter(|target| matches!(target.state, TargetState::LegacyLost))
            .map(|target| target.target.clone())
            .collect();
        let unknown = self.inflight.iter().any(|target| {
            matches!(target.state, TargetState::Checking | TargetState::Unknown)
        });
        let (phase, retry_targets) = if !refused.is_empty() {
            let detail = if unknown || !legacy_lost.is_empty() {
                format!("{}. Delivery unknown for other targets. Retry sends only to the refused targets.", failures(&self.inflight))
            } else {
                format!("{}. Retry sends only to those targets.", failures(&self.inflight))
            };
            (Phase::NotDelivered { detail }, refused)
        } else if !legacy_lost.is_empty() {
            (
                Phase::Unconfirmed {
                    detail: "Unsupported host: delivery unknown. A retry may run the prompt twice.".into(),
                },
                legacy_lost,
            )
        } else if unknown {
            let detail = if parking && self.inflight.iter().any(|target| matches!(target.state, TargetState::Checking)) {
                "Waiting for a connection to check delivery. Ctrl+R / Cmd+R: Reconnect"
            } else {
                "Delivery unknown. Not safe to resend."
            };
            (Phase::Unconfirmed { detail: detail.into() }, Vec::new())
        } else {
            // A delivered retry replaces only the attempted targets, not their siblings' receipts.
            for parked in &mut self.parked {
                if Rc::ptr_eq(&parked.submitted.draft, &submitted.draft) {
                    parked.inflight.retain(|target| {
                        !self.inflight.iter().any(|sent| sent.target == target.target)
                    });
                    parked.submitted.id = batch;
                    parked.submitted.restored = false;
                }
            }
            let receipt = self.inflight.iter().filter_map(|target| match &target.state {
                TargetState::Delivered { receipt } => Some(receipt.as_str()),
                _ => None,
            }).collect::<Vec<_>>().join(", ");
            let legacy = self.inflight.iter().all(|target| target.submission.is_none());
            (Phase::Delivered { receipt, legacy }, Vec::new())
        };
        let retry = (!retry_targets.is_empty()).then(|| Retry {
            draft: Rc::clone(&submitted.draft),
            targets: retry_targets,
        });
        let restore = !submitted.restored && retry.is_some();
        let keep = self.inflight.iter().any(needs_reconcile);
        self.report(batch, board, phase, retry);
        if restore {
            let submitted = self.submitted.as_mut().expect("in-flight draft");
            submitted.restored = true;
            let saved = submitted.draft.as_ref().clone();
            self.restore(Restoring { saved, batch: Some(batch) });
        }
        if !keep {
            self.inflight.clear();
            self.submitted = None;
        }
    }

    fn report(&mut self, batch: u64, board: BoardScope, phase: Phase, retry: Option<Retry>) {
        if self.status.get(&board).is_some_and(|status| {
            status.batch > batch || (status.retry.is_some() && retry.is_none())
        }) {
            return;
        }
        self.status.insert(board, Status { batch, phase, retry, dismissed: false });
    }

    fn fail_before_dispatch(&mut self, detail: &str) {
        let approved = self.approved.take().expect("approved targets");
        let submitted = self.submitted.take().expect("approved draft");
        let saved = submitted.draft.as_ref().clone();
        self.report(submitted.id, saved.board.clone(), Phase::NotDelivered { detail: detail.into() },
            Some(Retry { draft: submitted.draft, targets: approved.targets }));
        self.restore(Restoring { saved, batch: Some(submitted.id) });
    }

    fn restore(&mut self, restoring: Restoring) {
        if restoring.saved.board != self.board {
            self.boards.entry(restoring.saved.board.clone()).or_default().draft.prepend(restoring);
        } else if !self.waiting.is_empty() || !self.composition.is_empty() {
            self.deferred.push(restoring);
        } else {
            self.merge_live(restoring);
        }
    }

    fn flush_restored(&mut self) -> bool {
        if self.deferred.is_empty() || !self.waiting.is_empty() || !self.composition.is_empty() {
            return false;
        }
        for restoring in std::mem::take(&mut self.deferred) {
            self.merge_live(restoring);
        }
        true
    }

    fn merge_live(&mut self, restoring: Restoring) {
        if let Some(live) = &mut self.live {
            live.prepend(restoring);
        } else {
            self.edit_draft(|_, draft| draft.prepend(restoring));
            self.sync_picker();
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
        self.flush_restored();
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
            self.history = memory.history;
            self.last_agent = memory.last_agent;
            self.last_terminal = memory.last_terminal;
        } else {
            self.put_draft(Draft::default());
            self.targets.clear();
            self.targets_chosen = false;
            self.history.clear();
            self.last_agent = None;
            self.last_terminal = None;
        }
        self.recall = None;
        self.live = None;
        self.picker = false;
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
        if ticket != self.ticket || !self.inflight.iter().any(needs_reconcile) {
            return;
        }
        self.finish_batch(true);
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
        for target in self.inflight.iter_mut().filter(|target| needs_reconcile(target)) {
            target.state = TargetState::Checking;
        }
        self.submitted = Some(batch.submitted);
        self.ticket += 1;
        self.checking_phase();
        let calls = self
            .inflight
            .iter()
            .enumerate()
            .filter(|(_, target)| needs_reconcile(target))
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
            self.restore_chips(&board, tokens);
        }
        applied
    }

    fn restore_chips(&mut self, board: &BoardScope, mut tokens: Vec<Staged>) {
        let kept = if self.board == *board {
            self.live.as_ref().map_or(self.tokens.as_slice(), |live| &live.tokens)
        } else if let Some(memory) = self.boards.get(board) {
            &memory.draft.tokens
        } else {
            return;
        };
        let mut ids: HashSet<_> = kept.iter().map(|token| token.id.clone()).collect();
        if self.board == *board {
            ids.extend(self.deferred.iter().flat_map(|restoring| restoring.saved.tokens.iter().map(|token| token.id.clone())));
        }
        tokens.retain(|token| ids.insert(token.id.clone()));
        if tokens.is_empty() {
            return;
        }
        let saved = Saved {
            text: String::new(),
            tokens,
            board: board.clone(),
        };
        self.restore(Restoring { saved, batch: None });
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
        self.cursor = if previous {
            (self.cursor + count - 1) % count
        } else {
            (self.cursor + 1) % count
        };
    }

    fn step_menu(&mut self, previous: bool) {
        let count = self.items.iter().filter(|item| item.terminal).count();
        if count == 0 {
            return;
        }
        self.menu_cursor = if previous {
            (self.menu_cursor + count - 1) % count
        } else {
            (self.menu_cursor + 1) % count
        };
    }

    fn menu_id(&self) -> Option<&str> {
        self.items
            .iter()
            .filter(|item| item.terminal)
            .nth(self.menu_cursor)
            .map(|item| item.id.as_str())
    }

    fn refilter(&mut self) {
        if self.picker {
            self.sync_picker();
        }
    }
}



fn choose_targets(
    items: &[Item],
    selected: Option<&str>,
    last_agent: Option<&str>,
    last_terminal: Option<&str>,
) -> Vec<String> {
    let terminals: Vec<&Item> = items.iter().filter(|item| item.terminal).collect();
    if terminals.is_empty() {
        return Vec::new();
    }
    if let Some(id) = selected {
        if terminals.iter().any(|item| item.id == id) {
            return vec![id.to_owned()];
        }
    }
    if let Some(id) = last_agent {
        if terminals.iter().any(|item| item.id == id && item.agent) {
            return vec![id.to_owned()];
        }
    }
    let agents: Vec<_> = terminals.iter().filter(|item| item.agent).collect();
    if agents.len() == 1 {
        return vec![agents[0].id.clone()];
    }
    if let Some(id) = last_terminal {
        if terminals.iter().any(|item| item.id == id) {
            return vec![id.to_owned()];
        }
    }
    if terminals.len() == 1 {
        return vec![terminals[0].id.clone()];
    }
    Vec::new()
}

fn mention_query(text: &str, caret: usize) -> Option<(usize, String)> {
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
    Some((at, query.to_owned()))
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

#[cfg(test)]
fn mention_block(board: &str, root: &str, caller: Option<&String>, tokens: &[Staged]) -> String {
    if tokens.is_empty() {
        return String::new();
    }
    let mut out = vec![format!(
        "<canvas-mentions board=\"{}\" root=\"{}\">",
        attr(board),
        attr(root)
    )];
    let mut any_terminal = false;
    let mut any_other = false;
    for (index, token) in tokens.iter().enumerate() {
        let yours = if token.terminal && caller.is_some_and(|id| id == &token.object) {
            " (your terminal)"
        } else {
            ""
        };
        let title = if token.title.is_empty() {
            String::new()
        } else {
            format!(" \"{}\"", attr(&token.title))
        };
        out.push(format!(
            "[{}] {} {}{title}{yours}",
            index + 1,
            token.kind,
            token.object
        ));
        if !token.excerpt.is_empty() {
            out.push(format!("    {}", token.excerpt));
        }
        any_terminal |= token.terminal;
        any_other |= !token.terminal;
    }
    if any_other {
        out.push(
            "Read more with the easl SDK or CLI: easl get <id> --as graph; look with easl render <id>"
                .into(),
        );
    }
    if any_terminal {
        out.push(
            "Read more of a terminal: easl agent.read --target <id> (--block -1: its last command's output, -2 the one before)"
                .into(),
        );
    }
    out.push("</canvas-mentions>".into());
    out.join("\n")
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

fn needs_reconcile(target: &Inflight) -> bool {
    target.submission.is_some()
        && matches!(target.state, TargetState::Checking | TargetState::Unknown)
}

fn failures(inflight: &[Inflight]) -> String {
    inflight.iter().filter_map(|target| match &target.state {
        TargetState::NotDelivered { detail } => Some(format!("{}: {detail}", target.target)),
        TargetState::Unsent => Some(format!("{}: not sent", target.target)),
        _ => None,
    }).collect::<Vec<_>>().join("; ")
}

fn chip_range(text: &str, index: usize) -> Option<Range<usize>> {
    let mut at = mark_offset(text, index)?;
    let mut end = at + MARK.len_utf8();
    if text[end..].starts_with(' ') {
        end += 1;
    } else if text[..at].ends_with(' ') {
        at -= 1;
    }
    Some(at..end)
}

#[cfg(test)]
fn attr(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            '"' => '\'',
            '\n' | '\r' => ' ',
            other => other,
        })
        .collect()
}

fn window_id() -> String {
    format!("vw_{}", unique_tail())
}

fn submission_id() -> String {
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

fn scrub_marks(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains(MARK) {
        text.replace(MARK, "").into()
    } else {
        text.into()
    }
}

fn clip(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn rfc3339(secs: i64) -> String {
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

fn action_button(
    label: &'static str,
    cx: &Context<super::Viewer>,
    on: impl Fn(&mut super::Viewer, &mut Context<super::Viewer>) + 'static,
) -> Div {
    div()
        .flex_none()
        .px_2()
        .py(px(2.))
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(HAIRLINE))
        .text_size(px(11.))
        .text_color(rgb(INK))
        .cursor_pointer()
        .child(label)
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
                            waiting.came(draft, id, back.map(Insert::Text), keep)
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
            while let Some(call) = pending.pop_front() {
                let reconcile = matches!(call.kind, CallKind::Reconcile { .. });
                let Ok(current) = this.update(cx, |viewer, _| {
                    viewer.link == generation && viewer.host.is_some()
                }) else {
                    return;
                };
                let result = if current {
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
