//! Native prompt composer: a dock for a multi-line prompt, `@` mentions, per-target history,
//! and delivery receipts that never claim the host took a prompt before it says so.
//!
//! Return and Shift+Return insert a newline. Command+Return or Ctrl+Return sends. Escape leaves
//! the dock and keeps the draft. Up and Down in an empty dock walk that target's sent prompts.

use super::find::rank_query;
use super::{FOOTER, field_frame, heading, input_handler, list_row, no_rows};
use crate::palette::{ACCENT, ERROR, HAIRLINE, INK, MUTED, PANEL, TILE};
use crate::text_input::{self, Commit, Composition, Edit, Key, LINES, TextInput, Waiting};
use easl_desktop::{BoardObject, Kind, Scene};
use gpui::{
    Context, Div, Keystroke, MouseButton, Window, div, prelude::*, px, rgb,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;

const MARK: char = '\u{FFFC}';
const HISTORY_LIMIT: usize = 100;
const PICKER_ROWS: usize = 8;
const EPOCH_TIMEOUT: Duration = Duration::from_secs(10);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(30);

/// Ctrl+I or Cmd+I, not both, and not with Shift or Alt: Edit › Write Prompt.
pub(super) fn opens(stroke: &Keystroke) -> bool {
    let mods = stroke.modifiers;
    !mods.alt && !mods.shift && !mods.function && stroke.key == "i" && mods.control != mods.platform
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
            excerpt: clip(&excerpt.replace('\n', " "), 160),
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
    fn wire(&self) -> Value {
        json!({
            "id": self.id,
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
    Delivered { receipt: String },
    NotDelivered { detail: String },
    /// Lost reply, or a host `unknown`. `safe_retry` is false when resending could duplicate.
    Unconfirmed { detail: String, safe_retry: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostSupport {
    Unknown,
    Receipts,
    Unsupported,
}

enum TargetState {
    Sending,
    Checking,
    Delivered { receipt: String },
    NotDelivered { detail: String },
    Unknown,
    Unsent,
}

struct Inflight {
    submission: Option<String>,
    params: Value,
    state: TargetState,
}

#[derive(Clone, Debug)]
struct BoardMemory {
    text: String,
    tokens: Vec<Staged>,
    targets: Vec<String>,
    history: HashMap<String, Vec<Saved>>,
    last_agent: Option<String>,
    last_terminal: Option<String>,
}

pub(super) struct Composer {
    input: TextInput,
    waiting: Waiting<TextInput>,
    composition: Composition,
    tokens: Vec<Staged>,
    focused: bool,
    board: String,
    root: String,
    viewer: String,
    items: Vec<Item>,
    targets: Vec<String>,
    last_agent: Option<String>,
    last_terminal: Option<String>,
    history: HashMap<String, Vec<Saved>>,
    boards: HashMap<String, BoardMemory>,
    /// None: the live draft. Some: index into the primary target's history, newest last.
    recall: Option<usize>,
    live: Option<Saved>,
    picker: bool,
    picker_at: usize,
    matches: Vec<usize>,
    cursor: usize,
    target_menu: bool,
    menu_cursor: usize,
    support: HostSupport,
    epoch: Option<String>,
    phase: Option<Phase>,
    notice: Option<String>,
    inflight: Vec<Inflight>,
    submitted: Option<Saved>,
    /// `agent.prompt` calls emitted. Reconcile and epoch probes are not dispatches.
    prompt_calls: u32,
    /// Host answers that confirmed `typed` or `message`.
    executions: u32,
    ticket: u64,
    seq: u64,
    clock: i64,
    session: u64,
    unsupported_loss: bool,
}

pub(super) enum Pressed {
    Handled,
    Send(u64, Vec<Call>),
    Paste(u64),
    Copy(String),
    Cut(String, u64),
}

impl Composer {
    pub(super) fn new() -> Self {
        Self::at(unix_now())
    }

    /// `clock` is the unix seconds stamped on mentions and submissions.
    pub(super) fn at(clock: i64) -> Self {
        Self {
            input: TextInput::new(String::new(), LINES),
            waiting: Waiting::default(),
            composition: Composition::default(),
            tokens: Vec::new(),
            focused: false,
            board: String::new(),
            root: String::new(),
            viewer: "vw_desktopcomposer".into(),
            items: Vec::new(),
            targets: Vec::new(),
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
            support: HostSupport::Unknown,
            epoch: None,
            phase: None,
            notice: None,
            inflight: Vec::new(),
            submitted: None,
            prompt_calls: 0,
            executions: 0,
            ticket: 0,
            seq: 0,
            clock,
            session: 0,
            unsupported_loss: false,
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

    #[cfg(test)]
    pub(super) fn phase(&self) -> Option<&Phase> {
        self.phase.as_ref()
    }

    #[cfg(test)]
    pub(super) fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    #[cfg(test)]
    pub(super) fn support(&self) -> HostSupport {
        self.support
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
        self.unsupported_loss
            || matches!(
                self.phase,
                Some(Phase::NotDelivered { .. } | Phase::Unconfirmed { safe_retry: true, .. })
            )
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

    /// Cache a receipt epoch so the next send does not probe again.
    #[cfg(test)]
    pub(super) fn assume_epoch(&mut self, epoch: &str) {
        self.epoch = Some(epoch.to_owned());
        self.support = HostSupport::Receipts;
    }

    #[cfg(test)]
    pub(super) fn assume_unsupported(&mut self) {
        self.epoch = None;
        self.support = HostSupport::Unsupported;
    }

    pub(super) fn open(&mut self) {
        self.focused = true;
        self.notice = self.notice.take().filter(|_| self.inflight.is_empty());
    }

    /// Escape: leave the dock. The draft, mentions, and any unsettled receipt stay.
    pub(super) fn close(&mut self) {
        self.focused = false;
        self.picker = false;
        self.target_menu = false;
        self.composition.unmark();
    }

    pub(super) fn sync_scene(&mut self, scene: &Scene, selected: Option<&str>) {
        self.sync_items(&scene.board, &scene.root, items(scene), selected);
    }

    pub(super) fn sync_items(
        &mut self,
        board: &str,
        root: &str,
        items: Vec<Item>,
        selected: Option<&str>,
    ) {
        if self.viewer.is_empty() {
            self.viewer = format!("vw_{:016x}", self.fresh());
        }
        if !self.board.is_empty() && self.board != board {
            self.stash();
            self.load(board);
        }
        self.board = board.to_owned();
        self.root = root.to_owned();
        let gone = self.targets.iter().any(|id| {
            !items.iter().any(|item| item.terminal && item.id == *id)
        });
        self.items = items;
        if gone {
            self.targets.retain(|id| {
                self.items.iter().any(|item| item.terminal && item.id == *id)
            });
            self.attachment_changed();
        } else if self.targets.is_empty()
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
        self.exit_recall();
        if let Some(index) = self.targets.iter().position(|target| target == id) {
            self.targets.remove(index);
        } else if self.items.iter().any(|item| item.terminal && item.id == id) {
            self.targets.push(id.to_owned());
        }
        self.remember_targets();
    }

    #[cfg(test)]
    pub(super) fn set_targets(&mut self, ids: &[&str]) {
        self.exit_recall();
        self.targets = ids
            .iter()
            .filter(|id| self.items.iter().any(|item| item.terminal && item.id == **id))
            .map(|id| (*id).to_owned())
            .collect();
        self.remember_targets();
    }

    pub(super) fn remove_mention(&mut self, index: usize) {
        self.exit_recall();
        self.remove_token(index);
    }

    pub(super) fn commit_text(&mut self, range: Option<std::ops::Range<usize>>, text: &str) -> bool {
        let commit = self.composition.commit(&self.input, range, text);
        self.take(commit)
    }

    pub(super) fn compose(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        selected: Option<std::ops::Range<usize>>,
    ) -> bool {
        self.composition
            .mark(&self.input, range, text, selected, cfg!(target_os = "macos"))
    }

    pub(super) fn uncompose(&mut self, accept: bool) -> bool {
        if !accept {
            return self.composition.unmark();
        }
        let commit = self.composition.accept(&self.input);
        self.take(commit)
    }

    pub(super) fn paste_landed(&mut self, id: u64, pasted: Option<String>) -> bool {
        let mut keep = self.composition.held();
        let changed = self
            .waiting
            .came(&mut self.input, id, pasted, keep.as_mut_slice())
            .is_some_and(|heard| heard.changed);
        let moved = self.composition.moved(&self.input, keep);
        if changed {
            self.after_edit();
        }
        changed || moved
    }

    /// The prompt as the host matches it: each token is `[n]` in order, trimmed.
    #[cfg(test)]
    pub(super) fn prompt_text(&self) -> String {
        numbered(self.input.text())
    }

    /// The `<canvas-mentions>` block the drain builds from these staged mentions.
    #[cfg(test)]
    pub(super) fn mention_block(&self) -> String {
        mention_block(&self.board, &self.root, self.targets.first(), &self.tokens)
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
            return Pressed::Handled;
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
        match self.input.key(stroke) {
            Some(Key::Edit(edit)) => {
                if self.composition.unmark() && matches!(edit, Edit::Erase(_)) {
                    self.after_edit();
                    return Pressed::Handled;
                }
                self.waiting.edit(&mut self.input, edit);
                self.after_edit();
                Pressed::Handled
            }
            Some(Key::Kept) => Pressed::Handled,
            Some(Key::Paste) => {
                self.composition.unmark();
                let id = self.waiting.paste(&mut self.input);
                Pressed::Paste(id)
            }
            Some(Key::Copy) => Pressed::Copy(self.input.selected().to_owned()),
            Some(Key::Cut) => {
                self.composition.unmark();
                let cut = self.input.selected().to_owned();
                let id = self.waiting.cut(&mut self.input);
                self.after_edit();
                Pressed::Cut(cut, id)
            }
            None => Pressed::Handled,
        }
    }

    /// Start a send. Nothing is cleared until a prompt call is actually built.
    pub(super) fn begin(&mut self) -> Result<(u64, Vec<Call>), ()> {
        if !self.inflight.is_empty() {
            self.notice = Some("A prompt is still in flight.".into());
            return Err(());
        }
        if !self.composition.is_empty() {
            self.notice = Some("Finish the composition before sending. The draft was kept.".into());
            return Err(());
        }
        if self.targets.is_empty() {
            self.notice = Some("No terminal to send to. The draft was kept.".into());
            return Err(());
        }
        if numbered(self.input.text()).is_empty() {
            self.notice = Some("Nothing to send.".into());
            return Err(());
        }
        self.exit_recall();
        self.picker = false;
        self.target_menu = false;
        self.ticket += 1;
        self.unsupported_loss = false;
        self.phase = Some(Phase::Sending);
        self.notice = None;
        if self.support == HostSupport::Unknown {
            return Ok((
                self.ticket,
                vec![Call {
                    kind: CallKind::Epoch,
                    method: "agent.prompt_epoch",
                    params: json!({}),
                    timeout: EPOCH_TIMEOUT,
                }],
            ));
        }
        Ok((self.ticket, self.dispatch_calls()))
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
            self.notice = Some("Not safe to resend.".into());
            return Err(());
        }
        self.unsupported_loss = false;
        self.phase = None;
        self.notice = None;
        self.inflight.clear();
        self.begin()
    }

    pub(super) fn clear_status(&mut self) {
        if matches!(self.phase, Some(Phase::Sending | Phase::Checking)) {
            self.ticket += 1;
            self.inflight.clear();
            self.phase = Some(Phase::Unconfirmed {
                detail: "Delivery unknown. Not safe to resend.".into(),
                safe_retry: false,
            });
            return;
        }
        self.phase = None;
        self.notice = None;
        self.unsupported_loss = false;
    }

    pub(super) fn render(&self, cx: &Context<super::Viewer>) -> Div {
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
            .bg(rgb(PANEL))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if let Some(banner) = self.banner() {
            panel = panel.child(self.banner_row(banner, cx));
        }
        panel = panel.child(
            heading(
                div()
                    .text_size(px(13.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child("Prompt"),
                "Ctrl+I or ⌘I · ⌘↩ sends · Esc keeps the draft",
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
                        cx.listener(|viewer, event: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if event.click_count == 1 {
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
        if self.targets.is_empty() && self.items.iter().all(|item| !item.terminal) {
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
            .right_0()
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
        if let Some(phase) = &self.phase {
            return Some(match phase {
                Phase::Sending => "Sending…".into(),
                Phase::Checking => "Delivery unknown, checking…".into(),
                Phase::Delivered { receipt } => self.delivered_line(receipt),
                Phase::NotDelivered { detail } => format!("Not delivered. {detail}"),
                Phase::Unconfirmed { detail, .. } => detail.clone(),
            });
        }
        self.notice.clone()
    }

    fn delivered_line(&self, receipt: &str) -> String {
        if self.support == HostSupport::Unsupported {
            format!("Delivered ({receipt}). This host cannot reconcile a lost reply.")
        } else {
            format!("Delivered ({receipt})")
        }
    }

    fn banner_row(&self, text: String, cx: &Context<super::Viewer>) -> Div {
        let mut row = div()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(12.))
            .text_color(rgb(if matches!(self.phase, Some(Phase::Delivered { .. })) {
                ACCENT
            } else {
                ERROR
            }))
            .child(div().flex_1().child(text));
        if self.can_retry() {
            row = row.child(action_button("Retry", cx, |viewer, cx| {
                if let Ok((ticket, calls)) = viewer.composer.retry() {
                    viewer.pump_composer(ticket, calls, cx);
                }
                cx.notify();
            }));
        }
        if self.phase.is_some() || self.notice.is_some() {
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
        let changed = self
            .waiting
            .type_text(&mut self.input, at, &text)
            .unwrap_or(false);
        if changed {
            self.after_edit();
        }
        changed
    }

    fn insert(&mut self, text: &str) {
        self.exit_recall();
        self.composition.unmark();
        self.waiting.type_text(&mut self.input, None, text);
        self.after_edit();
    }

    fn after_edit(&mut self) {
        self.exit_recall();
        self.repair_tokens();
        self.sync_picker();
    }

    fn repair_tokens(&mut self) {
        let marks = self.input.text().chars().filter(|ch| *ch == MARK).count();
        if marks < self.tokens.len() {
            self.tokens.truncate(marks);
        } else if marks > self.tokens.len() {
            // A paste of a mark without a mention is not a mention.
            let text = self.input.text().replace(MARK, "");
            self.input.set(text);
            self.tokens.clear();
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
        let Some(&index) = self.matches.get(self.cursor) else {
            return;
        };
        let item = self.items[index].clone();
        if let Some(existing) = self.tokens.iter().position(|token| token.object == item.id) {
            self.remove_token(existing);
            self.delete_query();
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
            staged_at: rfc3339(self.clock),
            edited: false,
            terminal: item.terminal,
        };
        let caret = self.input.caret();
        let at = self.picker_at.min(caret);
        self.input.select(at..caret);
        let mark_index = self.input.text()[..at].chars().filter(|ch| *ch == MARK).count();
        self.waiting
            .type_text(&mut self.input, None, &format!("{MARK}"));
        self.tokens.insert(mark_index.min(self.tokens.len()), staged);
        self.picker = false;
        self.repair_tokens();
    }

    fn delete_query(&mut self) {
        let caret = self.input.caret();
        let at = self.picker_at.min(caret);
        if at < caret {
            self.input.select(at..caret);
            self.waiting.type_text(&mut self.input, None, "");
        }
    }

    fn remove_token(&mut self, index: usize) {
        let Some(at) = mark_offset(self.input.text(), index) else {
            self.tokens.truncate(index);
            return;
        };
        let text = self.input.text();
        let mut end = at + MARK.len_utf8();
        if text[end..].starts_with(' ') {
            end += 1;
        } else if at > 0 && text[..at].ends_with(' ') {
            let start = at - 1;
            self.input.select(start..end);
            self.waiting.type_text(&mut self.input, None, "");
            if index < self.tokens.len() {
                self.tokens.remove(index);
            }
            return;
        }
        self.input.select(at..end);
        self.waiting.type_text(&mut self.input, None, "");
        if index < self.tokens.len() {
            self.tokens.remove(index);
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
            self.live = Some(self.snapshot());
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
        if let Some(saved) = self.live.take() {
            self.apply_saved(&saved);
        } else {
            self.input.set(String::new());
            self.tokens.clear();
        }
        self.recall = None;
    }

    fn exit_recall(&mut self) {
        if self.recall.take().is_some() {
            self.live = None;
        }
    }

    fn apply_saved(&mut self, saved: &Saved) {
        self.input.set(saved.text.clone());
        self.tokens = saved.tokens.clone();
        self.repair_tokens();
    }

    fn snapshot(&self) -> Saved {
        Saved {
            text: self.input.text().to_owned(),
            tokens: self.tokens.clone(),
        }
    }

    fn primary_history(&self) -> &[Saved] {
        self.history
            .get(self.targets.first().map(String::as_str).unwrap_or(""))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }



    fn push_history(&mut self, saved: Saved) {
        let keys: Vec<String> = if self.targets.is_empty() {
            vec![String::new()]
        } else {
            self.targets.clone()
        };
        for key in keys {
            let history = self.history.entry(key).or_default();
            if history.last().is_some_and(|last| last.text == saved.text && last.tokens == saved.tokens)
            {
                continue;
            }
            history.push(saved.clone());
            if history.len() > HISTORY_LIMIT {
                history.drain(0..history.len() - HISTORY_LIMIT);
            }
        }
    }

    fn dispatch_calls(&mut self) -> Vec<Call> {
        let saved = self.snapshot();
        self.push_history(saved.clone());
        self.submitted = Some(saved);
        let text = numbered(&self.submitted.as_ref().unwrap().text);
        let tokens = self.submitted.as_ref().unwrap().tokens.clone();
        self.input.set(String::new());
        self.tokens.clear();
        let created_at = rfc3339(self.clock);
        self.targets
            .clone()
            .into_iter()
            .map(|target| {
                self.prompt_calls += 1;
                let submission = (self.support == HostSupport::Receipts).then(|| {
                    format!("sub_{:08x}", self.fresh())
                });
                let params = prompt_params(
                    &target,
                    &text,
                    &tokens,
                    &self.viewer,
                    self.epoch.as_deref(),
                    submission.as_deref(),
                    &created_at,
                );
                self.inflight.push(Inflight {
                    submission: submission.clone(),
                    params: params.clone(),
                    state: TargetState::Sending,
                });
                Call {
                    kind: CallKind::Prompt { submission },
                    method: "agent.prompt",
                    params,
                    timeout: PROMPT_TIMEOUT,
                }
            })
            .collect()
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
                self.epoch = Some(epoch.to_owned());
                self.support = HostSupport::Receipts;
                self.dispatch_calls()
            }
            Err(Fault::Refused { code, message }) if missing_epoch(&code, &message) => {
                self.support = HostSupport::Unsupported;
                self.epoch = None;
                self.dispatch_calls()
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
        let index = self.inflight_index(submission.as_deref());
        match result {
            Ok(value) => self.settle_value(index, &value, false),
            Err(Fault::Unsent) => {
                if let Some(index) = index {
                    self.inflight[index].state = TargetState::Unsent;
                }
                self.finish_batch();
                None
            }
            Err(Fault::Lost) => {
                if let Some(index) = index {
                    if self.inflight[index].submission.is_some() && self.support == HostSupport::Receipts
                    {
                        self.inflight[index].state = TargetState::Checking;
                        self.phase = Some(Phase::Checking);
                        return self.reconcile_call(index);
                    }
                    self.inflight[index].state = TargetState::Unknown;
                    self.unsupported_loss = self.support == HostSupport::Unsupported;
                }
                self.finish_batch();
                None
            }
            Err(Fault::Refused { code, message }) => {
                if let Some(index) = index {
                    self.inflight[index].state = TargetState::NotDelivered {
                        detail: format!("{code}: {message}"),
                    };
                }
                self.finish_batch();
                None
            }
        }
    }

    fn land_reconcile(&mut self, submission: &str, result: Result<Value, Fault>) -> Option<Call> {
        let index = self.inflight_index(Some(submission));
        match result {
            Ok(value) => self.settle_value(index, &value, true),
            Err(Fault::Lost) | Err(Fault::Unsent) => {
                self.phase = Some(Phase::Checking);
                index.and_then(|index| self.reconcile_call(index))
            }
            Err(Fault::Refused { .. }) => {
                if let Some(index) = index {
                    self.inflight[index].state = TargetState::Unknown;
                }
                self.finish_batch();
                None
            }
        }
    }

    fn settle_value(&mut self, index: Option<usize>, value: &Value, reconcile: bool) -> Option<Call> {
        let Some(index) = index else {
            return None;
        };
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
                }
                self.inflight[index].state = TargetState::Delivered { receipt };
                self.finish_batch();
                None
            }
            Some("not-delivered") => {
                let detail = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("The host confirmed this prompt was not delivered.")
                    .to_owned();
                self.inflight[index].state = TargetState::NotDelivered { detail };
                self.finish_batch();
                None
            }
            Some("pending") if reconcile => {
                self.inflight[index].state = TargetState::Checking;
                self.phase = Some(Phase::Checking);
                self.reconcile_call(index)
            }
            Some("unknown") => {
                self.inflight[index].state = TargetState::Unknown;
                self.finish_batch();
                None
            }
            _ if reconcile => {
                self.inflight[index].state = TargetState::Unknown;
                self.finish_batch();
                None
            }
            _ => {
                // A result with no confirmed delivery is not a delivery. Reconcile if we can.
                if self.inflight[index].submission.is_some() && self.support == HostSupport::Receipts
                {
                    self.inflight[index].state = TargetState::Checking;
                    self.phase = Some(Phase::Checking);
                    self.reconcile_call(index)
                } else {
                    self.inflight[index].state = TargetState::Unknown;
                    self.finish_batch();
                    None
                }
            }
        }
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
        })
    }

    fn inflight_index(&self, submission: Option<&str>) -> Option<usize> {
        if let Some(submission) = submission {
            return self
                .inflight
                .iter()
                .position(|inflight| inflight.submission.as_deref() == Some(submission));
        }
        self.inflight.iter().position(|inflight| {
            inflight.submission.is_none() && matches!(inflight.state, TargetState::Sending)
        })
    }

    fn finish_batch(&mut self) {
        if self.inflight.iter().any(|inflight| {
            matches!(inflight.state, TargetState::Sending | TargetState::Checking)
        }) {
            if self.inflight.iter().any(|inflight| matches!(inflight.state, TargetState::Checking))
            {
                self.phase = Some(Phase::Checking);
            }
            return;
        }
        let any_unknown = self
            .inflight
            .iter()
            .any(|inflight| matches!(inflight.state, TargetState::Unknown));
        let any_delivered = self
            .inflight
            .iter()
            .any(|inflight| matches!(inflight.state, TargetState::Delivered { .. }));
        let failed: Vec<String> = self
            .inflight
            .iter()
            .filter_map(|inflight| match &inflight.state {
                TargetState::NotDelivered { .. } | TargetState::Unsent => Some(detail_of(inflight)),
                _ => None,
            })
            .collect();
        if any_unknown {
            if self.unsupported_loss {
                self.restore_submitted();
                self.phase = Some(Phase::Unconfirmed {
                    detail: "Unsupported host: delivery unknown. A retry may run the prompt twice."
                        .into(),
                    safe_retry: true,
                });
            } else {
                self.phase = Some(Phase::Unconfirmed {
                    detail: "Delivery unknown. Not safe to resend.".into(),
                    safe_retry: false,
                });
            }
            self.inflight.clear();
            return;
        }
        if !failed.is_empty() && !any_delivered {
            self.restore_submitted();
            let detail = if self
                .inflight
                .iter()
                .all(|inflight| matches!(inflight.state, TargetState::Unsent))
            {
                "Nothing was sent. The draft was restored.".into()
            } else {
                format!("The draft was restored. {}", failed.join("; "))
            };

            self.phase = Some(Phase::NotDelivered { detail });
            self.inflight.clear();
            return;
        }
        if !failed.is_empty() {
            self.phase = Some(Phase::NotDelivered {
                detail: format!(
                    "Some targets were not delivered. Nothing was replayed. {}",
                    failed.join("; ")
                ),
            });
            self.inflight.clear();
            return;
        }
        let receipt = self
            .inflight
            .iter()
            .filter_map(|inflight| match &inflight.state {
                TargetState::Delivered { receipt } => Some(receipt.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(", ");
        self.phase = Some(Phase::Delivered { receipt });
        self.submitted = None;
        self.inflight.clear();
    }

    fn fail_before_dispatch(&mut self, detail: &str) {
        self.phase = Some(Phase::NotDelivered {
            detail: detail.to_owned(),
        });
        self.inflight.clear();
        self.submitted = None;
    }

    fn restore_submitted(&mut self) {
        let Some(saved) = self.submitted.take() else {
            return;
        };
        if self.input.text().trim().is_empty() && self.tokens.is_empty() {
            self.apply_saved(&saved);
        } else {
            let mut text = saved.text;
            if !text.is_empty() && !self.input.text().is_empty() {
                text.push(' ');
            }
            text.push_str(self.input.text());
            let mut tokens = saved.tokens;
            tokens.extend(self.tokens.clone());
            self.input.set(text);
            self.tokens = tokens;
            self.repair_tokens();
        }
    }

    fn attachment_changed(&mut self) {
        let warning = "The terminal changed. Text may already be present. Nothing was replayed.";
        self.notice = Some(warning.into());
        if self.inflight.is_empty() {
            return;
        }
        let delivered = self
            .inflight
            .iter()
            .any(|inflight| matches!(inflight.state, TargetState::Delivered { .. }));
        self.ticket += 1;
        self.inflight.clear();
        if !delivered {
            self.restore_submitted();
        }
        self.phase = Some(Phase::Unconfirmed {
            detail: warning.into(),
            safe_retry: false,
        });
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
        self.boards.insert(
            self.board.clone(),
            BoardMemory {
                text: self.input.text().to_owned(),
                tokens: self.tokens.clone(),
                targets: self.targets.clone(),
                history: self.history.clone(),
                last_agent: self.last_agent.clone(),
                last_terminal: self.last_terminal.clone(),
            },
        );
    }

    fn load(&mut self, board: &str) {
        if let Some(memory) = self.boards.remove(board) {
            self.input.set(memory.text);
            self.tokens = memory.tokens;
            self.targets = memory.targets;
            self.history = memory.history;
            self.last_agent = memory.last_agent;
            self.last_terminal = memory.last_terminal;
        } else {
            self.input.set(String::new());
            self.tokens.clear();
            self.targets.clear();
            self.history.clear();
            self.last_agent = None;
            self.last_terminal = None;
        }
        self.recall = None;
        self.live = None;
        self.picker = false;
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
    tokens: &[Staged],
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
        params["staged"] = Value::Array(tokens.iter().map(Staged::wire).collect());
    }
    params
}

fn missing_epoch(code: &str, message: &str) -> bool {
    code == "invalid_params" && message.contains("unknown method") && message.contains("agent.prompt_epoch")
}

fn detail_of(inflight: &Inflight) -> String {
    match &inflight.state {
        TargetState::NotDelivered { detail } => detail.clone(),
        TargetState::Unsent => "not sent".into(),
        _ => String::new(),
    }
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
        if self.composer.session() == 0 {
            self.composer.set_session(self.answering.stretch());
        }
        self.composer.open();
        self.keyboard.focus(window, cx);
        self.terminals.blur();
        self.browsers.blur();
        self.space_down = false;
        self.drag = None;
        cx.notify();
    }

    /// Edit › Write Prompt. The opening chord is latched so its repeat does not type.
    pub(super) fn open_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        self.switcher = None;
        self.focus_composer(window, cx);
        self.answering.latch();
        #[cfg(target_os = "linux")]
        if let Some(keys) = &mut self.keys {
            keys.latch_write_prompt();
        }
    }

    pub(super) fn composer_key(
        &mut self,
        stroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let session = self.composer.session();
        match self.composer.press(stroke) {
            Pressed::Send(ticket, calls) => self.pump_composer(ticket, calls, cx),
            Pressed::Paste(id) => self.paste_composer(session, id, window, cx),
            Pressed::Copy(text) => {
                crate::clipboard::write(cx, text).detach();
            }
            Pressed::Cut(text, id) => {
                Self::cut(window, cx, text, move |viewer, back, _, _| {
                    viewer.composer.session() == session && viewer.composer.paste_landed(id, back)
                });
            }
            Pressed::Handled => {}
        }
        cx.notify();
    }

    pub(super) fn pump_composer(&mut self, ticket: u64, calls: Vec<Call>, cx: &mut Context<Self>) {
        let Some(host) = self.host.clone() else {
            for call in calls {
                self.composer
                    .land(ticket, call.kind, Err(Fault::Unsent));
            }
            return;
        };
        cx.spawn(async move |this, cx| {
            let mut pending = calls;
            while !pending.is_empty() {
                let mut next = Vec::new();
                for call in pending {
                    let pause = matches!(call.kind, CallKind::Reconcile { .. });
                    let kind = call.kind.clone();
                    let id = format!("composer-{ticket}-{}", composer_rpc());
                    let result = host
                        .call(
                            id,
                            call.method.to_owned(),
                            call.params,
                            call.timeout,
                        )
                        .await;
                    let fault = match result {
                        Ok(value) => Ok(value),
                        Err(easl_desktop::TransportError::Unsent) => Err(Fault::Unsent),
                        Err(easl_desktop::TransportError::Server { code, message }) => {
                            Err(Fault::Refused { code, message })
                        }
                        Err(_) => Err(Fault::Lost),
                    };
                    let more = this
                        .update(cx, |viewer, cx| {
                            let more = viewer.composer.land(ticket, kind, fault);
                            cx.notify();
                            more
                        })
                        .unwrap_or_default();
                    if pause
                        && more
                            .iter()
                            .any(|follow| matches!(follow.kind, CallKind::Reconcile { .. }))
                    {
                        smol::Timer::after(Duration::from_millis(500)).await;
                    }
                    next.extend(more);
                }
                pending = next;
            }
        })
        .detach();
    }

    fn paste_composer(&self, session: u64, id: u64, window: &Window, cx: &mut Context<Self>) {
        let pasted = crate::clipboard::text(cx, session, id);
        cx.spawn_in(window, async move |this, cx| {
            let pasted = pasted.await.map(crate::answering::Pasted::into_line);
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
