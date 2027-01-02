//! What the user does in a changes tile: Stage, Unstage and Discard and their undo, the keys of the
//! tile that has the keyboard, and the text that is selected in it.

#[path = "changes_git.rs"]
mod git;
pub(super) use git::{Action, Diff, DiffFile, DiffHunk, Line, Model, Scope, look, read as read_git, wrap};

use super::canvas_edit::{Replay, ReviewReplay};
use super::changes_tiles::{Layout, Reveal, Shown};
use super::content_links::resolved;
use super::{BODY_ZOOM, CanvasHit, Keys, Tool, Viewer, xy};
use crate::answering::typed_key;
use easl_desktop::{BoardObject, CodeHost, Kind, ReviewChange};
use git::{Refused, Swap};
use gpui::{Context, KeyDownEvent, MouseDownEvent, Pixels, Point, Window, point, px};
use smol::channel::{self, Receiver};
use std::{future::Future, ops::Range, sync::Arc};
use unicode_segmentation::UnicodeSegmentation;

/// The longest filter.
const FILTER: usize = 256;

/// An action that git did, which the viewer undoes.
pub(super) struct ReviewStep {
    pub board: String,
    tile: String,
    scope: Scope,
    top: String,
    swap: Swap,
}

/// A file of a diff, its hunk or some lines of that, as the user saw it.
struct Target {
    tile: String,
    seen: Arc<Shown>,
    at: (usize, Option<usize>),
    lines: Option<Range<usize>>,
}

impl Target {
    /// Where `tile` has it in what it shows now, if it still does.
    fn place(&self, tile: &str, shown: &Shown) -> Option<(usize, Option<usize>)> {
        if self.tile == tile { shown.place(&self.seen, self.at) } else { None }
    }
}

/// A Stage, Unstage or Discard that git does, or is yet to.
pub(super) struct Change {
    origin: Origin,
    host: CodeHost,
    target: Target,
    pub action: Action,
}

impl Change {
    pub fn tile(&self) -> &str {
        &self.target.tile
    }

    pub fn place(&self, tile: &str, shown: &Shown) -> Option<(usize, Option<usize>)> {
        self.target.place(tile, shown)
    }

    async fn act(&self) -> Result<Swap, Refused> {
        let Target { seen, at, lines, .. } = &self.target;
        git::act_on(&self.host, &self.origin.scope, &seen.model, *at, lines.clone(), self.action).await
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Input {
    Click,
    /// `r`, which text can hold: it only ever asks.
    Key,
}

/// Text selected in a hunk, from a line and a place in it to where the pointer is or was let go.
struct Picked {
    tile: String,
    model: u64,
    hunk: (usize, usize),
    from: (usize, usize),
    to: (usize, usize),
    /// The press was on the line numbers, which takes whole lines.
    lines: bool,
    held: bool,
    moved: bool,
}

impl Picked {
    fn is_in(&self, tile: &str, model: u64, hunk: (usize, usize)) -> bool {
        self.moved && self.tile == tile && self.model == model && self.hunk == hunk
    }

    fn bounds(&self) -> [(usize, usize); 2] {
        [self.from.min(self.to), self.from.max(self.to)]
    }

    fn text(&self, shown: &Shown) -> String {
        let lines = &shown.diff.files[self.hunk.0].hunks[self.hunk.1].lines;
        let [(first, start), (last, end)] = self.bounds();
        (first..=last).map(|at| {
            let text = &lines[at].text;
            let start = if at == first && !self.lines { start } else { 0 };
            let end = if at == last && !self.lines { end } else { text.len() };
            &text[start..end]
        }).collect::<Vec<_>>().join("\n")
    }
}

#[derive(Default)]
pub(super) struct Review {
    /// The tile that has the keyboard, while it stays the one selected.
    keys: Option<String>,
    /// That tile's filter takes what is typed.
    filtering: bool,
    /// The Discard button that reads `Discard?`.
    question: Option<Target>,
    picked: Option<Picked>,
    running: Option<Receiver<()>>,
    /// Git refused one of the changes that it does one after the other.
    refused: bool,
    /// Buttons came back, maybe under the pointer. GPUI draws them hovered then without noting it, so it
    /// does not draw them again when the pointer leaves: its next move does.
    pub(super) redrawn: bool,
}

impl Review {
    /// Whether the pointer holds a selection of text.
    pub(super) fn dragging(&self) -> bool {
        self.picked.as_ref().is_some_and(|picked| picked.held)
    }

    pub(super) fn leave(&mut self) {
        self.keys = None;
        self.filtering = false;
        self.question = None;
        self.picked = None;
    }

    pub(super) fn drop_question(&mut self) -> bool {
        self.question.take().is_some()
    }

    /// The action under way and those that wait end before the viewer does.
    pub(super) fn stop(&mut self, waiting: Vec<Arc<Change>>) -> impl Future<Output = ()> + use<> {
        let running = self.running.take();
        async move {
            if let Some(running) = running {
                let _ = running.recv().await;
            }
            for change in waiting {
                let _ = change.act().await;
            }
        }
    }

    pub(super) fn filtering(&self) -> bool {
        self.filtering
    }

    /// The file or hunk whose Discard waits for a yes.
    pub(super) fn asks(&self, tile: &str, shown: &Shown) -> Option<(usize, Option<usize>)> {
        self.question.as_ref()?.place(tile, shown)
    }

    /// The part of a line that is selected, of a text of `length`, and whether all of the line is.
    pub(super) fn selected(
        &self, tile: &str, model: u64, (file, hunk, line): (usize, usize, usize), length: usize,
    ) -> Option<(Range<usize>, bool)> {
        let picked = self.picked.as_ref().filter(|picked| picked.is_in(tile, model, (file, hunk)))?;
        let [(first, start), (last, end)] = picked.bounds();
        if !(first..=last).contains(&line) {
            return None;
        }
        if picked.lines {
            return Some((0..length, true));
        }
        Some((if line == first { start } else { 0 }..if line == last { end } else { length }, false))
    }

    /// The hunk that holds the selected lines, and those lines.
    pub(super) fn picked_in(&self, tile: &str, model: u64) -> Option<((usize, usize), Range<usize>)> {
        let picked = self.picked.as_ref()?;
        let [(first, _), (last, _)] = picked.bounds();
        picked.is_in(tile, model, picked.hunk).then_some((picked.hunk, first..last + 1))
    }

    /// The selected lines of a hunk, if any of them is a changed one: an action takes those alone.
    pub(super) fn picked_lines(&self, tile: &str, model: u64, hunk: (usize, usize), lines: &[Line]) -> Option<Range<usize>> {
        let [(first, _), (last, _)] = self.picked.as_ref().filter(|picked| picked.is_in(tile, model, hunk))?.bounds();
        lines[first..=last].iter().any(|line| line.mark != b' ').then_some(first..last + 1)
    }
}

/// Which tile asked git for something, and what the notice says once it is done.
#[derive(Clone)]
struct Origin {
    board: String,
    tile: String,
    scope: Scope,
    top: String,
    done: &'static str,
}

impl Viewer {
    /// The changes tile that has the keyboard.
    pub(super) fn changes_keys(&self) -> Option<&str> {
        self.review.keys.as_deref().filter(|&id| {
            self.selection.single() == Some(id) && self.tool == Tool::Select && !self.drawer
                && matches!(self.answering.keys(), Keys::Browse)
        })
    }

    /// The filter of a changes tile takes what is typed.
    pub(super) fn filters_changes(&self) -> bool {
        self.review.filtering && self.changes_keys().is_some()
    }

    pub(super) fn changes_layout(&self, id: &str) -> Option<Layout> {
        let object = self.scene.as_ref()?.object(id).filter(|object| object.kind == Kind::Changes)?;
        let zoom = self.camera.zoom();
        Layout::new(object, self.camera.screen_frame(object.frame), zoom).filter(|_| zoom >= BODY_ZOOM)
    }

    /// Gives a tile the keyboard, at `at` or else at the first hunk in view.
    pub(super) fn enter_changes(
        &mut self, id: &str, at: Option<(usize, Option<usize>)>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        if self.changes_keys() != Some(id) {
            self.leave_tile(window, cx);
            self.selection.select(id);
            self.edits.stroke_notice = None;
            self.acknowledge_selection(false, cx);
            if self.changes_layout(id).is_some_and(|layout| layout.has_buttons()) {
                self.review.keys = Some(id.to_owned());
            }
        }
        (self.review.filtering, self.review.picked) = (false, None);
        match at {
            Some(at) => self.changes.pick(id, at, Reveal::No),
            None => self.changes.pick_first(id),
        }
        cx.notify();
    }

    /// A press of the button of a header that is `at` of the diff `seen`.
    pub(super) fn press_change(
        &mut self, id: &str, action: Action, seen: &Shown, at: (usize, Option<usize>), window: &mut Window, cx: &mut Context<Self>,
    ) {
        let Some(at) = self.changes.shown(id).and_then(|shown| shown.place(seen, at)) else {
            self.edits.notice = Some(Refused::Stale.notice(false).into());
            return cx.notify();
        };
        let (question, picked) = (self.review.question.take(), self.review.picked.take());
        self.enter_changes(id, Some(at), window, cx);
        (self.review.question, self.review.picked) = (question, picked);
        self.change(id, action, at, Input::Click, cx);
    }

    pub(super) fn go_to_changed_file(&mut self, id: &str, file: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.changes.fold(id, file, false);
        self.enter_changes(id, None, window, cx);
        self.changes.pick(id, (file, None), Reveal::Top);
    }

    pub(super) fn toggle_changed_file(&mut self, id: &str, file: usize, window: &mut Window, cx: &mut Context<Self>) {
        let fold = !self.changes.is_folded(id, file);
        self.changes.fold(id, file, fold);
        self.enter_changes(id, Some((file, None)), window, cx);
    }

    /// Marks a file as viewed, which folds it, or no longer. Whether it is now.
    pub(super) fn toggle_viewed(&mut self, id: &str, file: usize, cx: &mut Context<Self>) -> bool {
        cx.notify();
        if !self.can_review() {
            return false;
        }
        let Some((viewed, now)) = self.changes.toggle_viewed(id, file) else { return false };
        self.edits.queue_review(id, ReviewChange::Viewed(viewed));
        self.drain_edits();
        now
    }

    pub(super) fn can_review(&mut self) -> bool {
        let can = self.edit_scene().is_some();
        if !can {
            self.edits.notice = Some("Board editing is unavailable.".into());
        }
        can
    }

    /// Opens the menu of what the tile `id` can be compared with, under its title.
    pub(super) fn choose_base(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_changes(id, None, window, cx);
        if self.can_review() && let Some(layout) = self.changes_layout(id) {
            let area = layout.rows();
            self.open_compare_menu(id, point(px((area.x + 4. * layout.scale) as f32), px(area.y as f32)), window, cx);
        }
    }

    pub(super) fn compare_with(&mut self, id: &str, base: &str) {
        if self.can_review() {
            self.edits.queue_review(id, ReviewChange::Base(base.to_owned()));
            self.drain_edits();
        }
    }

    pub(super) fn filter_changes(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_changes(id, None, window, cx);
        self.review.filtering = self.review.keys.is_some();
    }

    /// Asks git for `action` on a file or hunk that the tile shows, once it has done what it was asked before.
    fn change(&mut self, id: &str, action: Action, at: (usize, Option<usize>), input: Input, cx: &mut Context<Self>) {
        let question = self.review.question.take();
        cx.notify();
        let Some(shown) = self.changes.shown(id).cloned() else { return };
        // Its row says that git is at it.
        if self.edits.changing(id, &shown).any(|(busy, _)| busy == at) {
            return;
        }
        let Some(scene) = self.edit_scene() else {
            self.edits.notice = Some("Board editing is unavailable.".into());
            return;
        };
        let Some(comparison) = scene.object(id).and_then(|object| object.comparison.as_deref()) else { return };
        let (board, scope) = (scene.board.clone(), Scope::new(&scene.root, comparison));
        let ((file, hunk), model) = (at, &shown.model);
        if !model.offers(file, hunk, action) {
            self.edits.notice = Some(model.refusal(file, action).into());
            return;
        }
        let lines = hunk.and_then(|hunk| {
            self.review.picked_lines(id, shown.number, (file, hunk), &shown.diff.files[file].hunks[hunk].lines)
        });
        if let Err(refusal) = model.request(file, hunk, lines.clone(), action) {
            self.edits.notice = Some(refusal.into());
            return;
        }
        let asked = input == Input::Click
            && question.is_some_and(|question| question.place(id, &shown) == Some(at) && question.lines == lines);
        let origin = Origin { board, tile: id.to_owned(), scope, top: model.top.clone(), done: match action {
            Action::Stage => "Staged.",
            Action::Unstage => "Unstaged.",
            Action::Discard => "Discarded.",
        } };
        let target = Target { tile: id.to_owned(), seen: shown, at, lines };
        if action == Action::Discard && !asked {
            self.review.question = Some(target);
            return;
        }
        let Some(host) = self.changes.link.as_ref().and_then(CodeHost::of) else { return };
        if !self.edits.reviewing() {
            self.edits.notice = None;
        }
        self.edits.queue_change(Change { origin, host, target, action });
        self.run_review(cx);
    }

    /// Has git do the change whose turn it is, or the undo or redo.
    pub(super) fn run_review(&mut self, cx: &mut Context<Self>) {
        if let Some(replay) = self.edits.take_review_replay() {
            self.replay_review(replay, cx);
        }
        if let Some(change) = self.edits.next_change() {
            self.run_git(change.origin.clone(), None, async move { change.act().await }, cx);
        }
    }

    /// Starts the undo or redo that the history came to.
    fn replay_review(&mut self, replay: ReviewReplay, cx: &mut Context<Self>) {
        let review = &replay.review;
        if self.scene.as_ref().is_none_or(|scene| scene.board != review.board) {
            self.edits.cancel_review();
            return;
        }
        let origin = Origin {
            board: review.board.clone(),
            tile: review.tile.clone(),
            scope: review.scope.clone(),
            top: review.top.clone(),
            done: if replay.direction == Replay::Undo { "Undone." } else { "Redone." },
        };
        let Some(host) = self.changes.link.as_ref().and_then(CodeHost::of) else {
            self.edits.cancel_review();
            return;
        };
        let (scope, request) = (review.scope.clone(), review.swap.request());
        self.run_git(origin, Some(replay), async move { git::act(&host, &scope, request).await }, cx);
    }

    fn run_git(
        &mut self, origin: Origin, replay: Option<ReviewReplay>, act: impl Future<Output = Result<Swap, Refused>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let (send, receive) = channel::bounded(1);
        let (ended, running) = channel::bounded(1);
        self.review.running = Some(running);
        // On its own, so that closing the board does not stop git halfway.
        cx.background_executor().spawn(async move {
            let _ = send.try_send(act.await);
            drop::<channel::Sender<()>>(ended);
        }).detach();
        cx.spawn(async move |this, cx| {
            let Ok(done) = receive.recv().await else { return };
            let _ = this.update(cx, |viewer, cx| viewer.finish_change(origin, replay, done, cx));
        })
        .detach();
    }

    /// What git did is in the history before anything is read again.
    fn finish_change(
        &mut self, origin: Origin, replay: Option<ReviewReplay>, done: Result<Swap, Refused>, cx: &mut Context<Self>,
    ) {
        let Origin { board, tile, scope, top, done: said } = origin;
        self.review.running = None;
        let refused = done.as_ref().err().map(|refused| refused.notice(replay.is_some()));
        // What git refused stays said while it does the rest.
        if refused.is_some() || !self.review.refused {
            self.edits.notice = Some(refused.unwrap_or(said).into());
        }
        self.review.refused = (self.review.refused || refused.is_some()) && self.edits.changes_wait();
        if self.scene.as_ref().is_some_and(|scene| scene.board == board) {
            if done.is_ok() {
                self.review.picked = None;
            }
            self.review.redrawn = true;
            self.changes.refresh_worktree(&top, &tile);
        }
        let step = done.ok().map(|swap| ReviewStep { board, tile, scope, top, swap });
        self.edits.finish_review(replay, step);
        self.drain_edits();
        self.run_review(cx);
        cx.notify();
    }

    /// Whether a key leaves the question of a Discard standing: `r` asks again, and the confirming
    /// chord answers. Any other drops it.
    pub(super) fn answers_discard(&self, event: &KeyDownEvent) -> bool {
        self.changes_keys().is_some()
            && matches!(ChangesKey::of(event), Some(ChangesKey::Confirm | ChangesKey::Act(Action::Discard, _)))
    }

    /// Takes a key for the changes tile that has the keyboard, or Enter to give it to the one selected.
    pub(super) fn changes_key(
        &mut self, event: &KeyDownEvent, held: bool, window: &mut Window, cx: &mut Context<Self>,
    ) -> bool {
        if !self.keyboard.is_focused(window) || self.drag.is_some() || self.space_down {
            return false;
        }
        if let Some(id) = self.selection.single()
            && copies(event)
            && let Some(text) = self.changes_selected_text(id)
        {
            cx.stop_propagation();
            if !held {
                crate::clipboard::write(cx, text).detach();
            }
            return true;
        }
        if self.filters_changes() {
            self.changes_filter_key(event, held, cx);
            return true;
        }
        let Some(key) = ChangesKey::of(event) else { return false };
        let Some(id) = self.changes_keys().map(str::to_owned) else {
            if key != ChangesKey::Open || held || self.drawer || self.tool != Tool::Select
                || !matches!(self.answering.keys(), Keys::Browse)
            {
                return false;
            }
            let Some(id) = self.selection.single().map(str::to_owned) else { return false };
            if self.changes_layout(&id).is_none_or(|layout| !layout.has_buttons()) || self.changes.shown(&id).is_none() {
                return false;
            }
            cx.stop_propagation();
            self.latch_key();
            self.review.keys = Some(id.clone());
            self.changes.pick_first(&id);
            cx.notify();
            return true;
        };
        cx.stop_propagation();
        if held && !matches!(key, ChangesKey::Hunk(_) | ChangesKey::File(_) | ChangesKey::Lines(_)) {
            return true;
        }
        cx.notify();
        if key == ChangesKey::Leave {
            if self.review.picked.take().is_some() {
                return true;
            }
            if self.changes.filter(&id).is_empty() {
                self.review.leave();
            } else {
                self.changes.set_filter(&id, String::new());
            }
            return true;
        }
        let Some(shown) = self.changes.shown(&id).cloned() else { return true };
        if key == ChangesKey::Filter {
            self.review.filtering = shown.diff.files.len() > 1;
            return true;
        }
        if key == ChangesKey::Base {
            self.choose_base(&id, window, cx);
            return true;
        }
        let Some((file, hunk)) = self.changes.current(&id) else { return true };
        match key {
            ChangesKey::Hunk(forward) => self.changes.step(&id, forward, false),
            ChangesKey::File(forward) => self.changes.step(&id, forward, true),
            ChangesKey::Lines(forward) => {
                if let Some(hunk) = hunk {
                    self.pick_changed_lines(id, &shown, (file, hunk), forward);
                }
            }
            ChangesKey::Fold(fold) => {
                self.changes.fold(&id, file, fold);
                self.changes.pick(&id, (file, hunk.filter(|_| !fold)), Reveal::Whole);
            }
            ChangesKey::Viewed => {
                if self.toggle_viewed(&id, file, cx) {
                    self.changes.step(&id, true, true);
                }
            }
            ChangesKey::Open => {
                if shown.diff.files[file].hunks.is_empty() {
                    return true;
                }
                match shown.target(file, hunk.unwrap_or(0), None) {
                    Some((path, line)) => self.open_code_at(&path, line, Some(&shown.model.top), window, cx),
                    None => self.edits.notice = Some("The file is deleted.".into()),
                }
            }
            ChangesKey::Act(action, whole) => {
                self.changes.pick(&id, (file, hunk), Reveal::Whole);
                self.change(&id, action, (file, hunk.filter(|_| !whole)), Input::Key, cx);
            }
            ChangesKey::Confirm => {
                // Discard only what the user can see asked about.
                let Some((file, hunk)) = self.review.asks(&id, &shown) else { return true };
                if self.changes.sees(&id, file, hunk) {
                    self.change(&id, Action::Discard, (file, hunk), Input::Click, cx);
                } else {
                    self.changes.pick(&id, (file, hunk), Reveal::Whole);
                }
            }
            ChangesKey::Leave | ChangesKey::Filter | ChangesKey::Base => unreachable!("handled above"),
        }
        true
    }

    /// Selects the first changed line of a hunk, or the last, and then one more or less.
    fn pick_changed_lines(&mut self, id: String, shown: &Shown, (file, hunk): (usize, usize), forward: bool) {
        let lines = &shown.diff.files[file].hunks[hunk].lines;
        let picked = self.review.picked.take().filter(|picked| picked.is_in(&id, shown.number, (file, hunk)));
        let (from, to) = match picked {
            Some(Picked { from, to, .. }) => (from.0, if forward { (to.0 + 1).min(lines.len() - 1) } else { to.0.saturating_sub(1) }),
            None => {
                let mut changed = (0..lines.len()).filter(|&line| lines[line].mark != b' ');
                let line = if forward { changed.next() } else { changed.next_back() }.unwrap_or(0);
                (line, line)
            }
        };
        self.changes.show_line(&id, (file, hunk), to);
        self.review.picked = Some(Picked {
            tile: id, model: shown.number, hunk: (file, hunk), from: (from, 0), to: (to, 0), lines: true, held: false, moved: true,
        });
    }

    /// A key while the filter is typed.
    fn changes_filter_key(&mut self, event: &KeyDownEvent, held: bool, cx: &mut Context<Self>) {
        cx.stop_propagation();
        cx.notify();
        let Some(id) = self.changes_keys().map(str::to_owned) else { return };
        let typed = typed_key(event);
        let mods = typed.modifiers;
        let mut filter = self.changes.filter(&id).to_owned();
        match typed.key.as_str() {
            "escape" => {
                self.review.filtering = false;
                filter.clear();
            }
            "enter" | "down" | "tab" if !held => {
                self.review.filtering = false;
                self.changes.pick_first(&id);
                return;
            }
            "backspace" if mods.control || mods.platform || mods.alt => filter.clear(),
            "backspace" => filter.truncate(filter.grapheme_indices(true).next_back().map_or(0, |(at, _)| at)),
            _ if !mods.control && !mods.platform
                && let Some(text) = typed.key_char.as_deref()
                && !text.chars().any(char::is_control) && filter.len() + text.len() <= FILTER => filter.push_str(text),
            _ => return,
        }
        self.changes.set_filter(&id, filter);
    }

    /// The text selected in the changes tile `id`.
    pub(super) fn changes_selected_text(&self, id: &str) -> Option<String> {
        let picked = self.review.picked.as_ref().filter(|picked| picked.tile == id && picked.moved)?;
        let shown = self.changes.shown(id).filter(|shown| shown.number == picked.model)?;
        Some(picked.text(shown)).filter(|text| !text.is_empty())
    }

    /// A press on the lines of a changes tile: on their numbers to open one or select whole lines, and
    /// on their text to select that.
    pub(super) fn changes_press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let at = xy(event.position);
        let Some((id, aim)) = self.scene.as_ref().filter(|_| !event.modifiers.shift).and_then(|scene| {
            let members = self.active_group(scene).map(BoardObject::members);
            let object = Self::object_at(scene, self.camera, CanvasHit::Select { shapes: false }, self.edits.preview(), at, members)
                .filter(|object| object.kind == Kind::Changes && self.content_hit(&object.id, event.position, window))?;
            let frame = self.camera.screen_frame(object.frame);
            if self.selection.single() == Some(object.id.as_str()) && self.edit_scene().is_some()
                && super::Handle::at(frame, at).is_some()
            {
                return None;
            }
            let layout = Layout::new(object, frame, self.camera.zoom())?;
            Some((object.id.clone(), self.changes.aim(&object.id, layout, at, None, window)?))
        }) else { return false };
        let Some(model) = self.changes.shown(&id).map(|shown| shown.number) else { return false };
        self.enter_changes(&id, Some((aim.file, Some(aim.hunk))), window, cx);
        if aim.byte.is_some() && event.modifiers.secondary(cx) {
            self.open_changed_line(&id, aim.file, aim.hunk, aim.line, window, cx);
            return true;
        }
        let from = (aim.line, aim.byte.unwrap_or(0));
        self.review.picked = Some(Picked {
            tile: id, model, hunk: (aim.file, aim.hunk), from, to: from, lines: aim.byte.is_none(), held: true, moved: false,
        });
        true
    }

    /// Follows a press on the lines of a changes tile, until the button is let go.
    pub(super) fn changes_drag(&mut self, at: Point<Pixels>, down: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(picked) = self.review.picked.as_ref().filter(|picked| picked.held) else { return false };
        let aim = self.changes_layout(&picked.tile)
            .filter(|_| self.changes.shown(&picked.tile).is_some_and(|shown| shown.number == picked.model))
            .and_then(|layout| self.changes.aim(&picked.tile, layout, xy(at), Some(picked.hunk), window));
        let picked = self.review.picked.as_mut().unwrap();
        picked.held = down;
        if let Some(aim) = aim {
            let to = (aim.line, if picked.lines { 0 } else { aim.byte.unwrap_or(0) });
            if to != picked.to {
                (picked.to, picked.moved) = (to, true);
                cx.notify();
            }
        }
        if !down && !picked.moved {
            let Picked { tile, hunk: (file, hunk), from, lines, .. } = self.review.picked.take().unwrap();
            if lines {
                self.open_changed_line(&tile, file, hunk, from.0, window, cx);
            }
        }
        true
    }

    fn open_changed_line(
        &mut self, id: &str, file: usize, hunk: usize, line: usize, window: &mut Window, cx: &mut Context<Self>,
    ) {
        let Some(shown) = self.changes.shown(id).cloned() else { return };
        match shown.target(file, hunk, Some(line)) {
            Some((path, line)) => self.open_code_at(&path, line, Some(&shown.model.top), window, cx),
            None => self.edits.notice = Some("The file is deleted.".into()),
        }
        cx.notify();
    }

    /// Where the line at `at` is in the working tree: its file, whole, and its number.
    pub(super) fn changed_line(&self, object: &BoardObject, at: [f64; 2], window: &Window) -> Option<(String, usize)> {
        let aim = self.changes.aim(&object.id, self.changes_layout(&object.id)?, at, None, window)?;
        let shown = self.changes.shown(&object.id)?;
        let (path, line) = shown.target(aim.file, aim.hunk, Some(aim.line))?;
        Some((resolved(&path, &shown.model.top).into_owned(), line))
    }
}

/// The chord that copies text everywhere.
pub(super) fn copies(event: &KeyDownEvent) -> bool {
    let typed = typed_key(event);
    let mods = typed.modifiers;
    typed.key == "c" && mods.control != mods.platform && !mods.alt && !mods.shift && !mods.function
}

/// The keys of a changes tile, as Swift's `ChangesKey` has them, and those that it lacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChangesKey {
    /// The next hunk, or with false the one before.
    Hunk(bool),
    File(bool),
    /// Selects lines of the hunk down to the next one, or with false up to the one before.
    Lines(bool),
    /// Folds the file, or with false unfolds it.
    Fold(bool),
    Viewed,
    Filter,
    /// The menu of what to compare with.
    Base,
    Open,
    /// On the hunk, or with true on the whole file.
    Act(Action, bool),
    Confirm,
    Leave,
}

impl ChangesKey {
    fn of(event: &KeyDownEvent) -> Option<Self> {
        let typed = typed_key(event);
        let mods = typed.modifiers;
        if mods.alt || mods.function {
            return None;
        }
        if mods.control || mods.platform {
            return (typed.key == "backspace" && !mods.shift && mods.control != mods.platform).then_some(Self::Confirm);
        }
        Some(match (typed.key.as_str(), mods.shift) {
            ("j" | "down", false) => Self::Hunk(true),
            ("k" | "up", false) => Self::Hunk(false),
            ("down", true) => Self::Lines(true),
            ("up", true) => Self::Lines(false),
            ("j", true) | ("]", false) => Self::File(true),
            ("k", true) | ("[", false) => Self::File(false),
            ("left", false) => Self::Fold(true),
            ("right", false) => Self::Fold(false),
            ("v", false) => Self::Viewed,
            ("/", _) => Self::Filter,
            ("b", false) => Self::Base,
            ("enter", false) => Self::Open,
            ("s", whole) => Self::Act(Action::Stage, whole),
            ("u", whole) => Self::Act(Action::Unstage, whole),
            ("r", whole) => Self::Act(Action::Discard, whole),
            ("escape", false) => Self::Leave,
            _ => return None,
        })
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use super::super::canvas_edit::{Edits, Selection};
    use super::super::changes_tiles::Viewed;
    use easl_desktop::{Comparison, DrawingChange, DrawingColor, EditAction, EditOutcome, Scene};
    use gpui::Keystroke;
    use serde_json::json;

    /// What a tile shows of `patch`, as easld would give it out.
    pub(in crate::viewer) fn diff(patch: &str) -> Diff {
        let comparison = Comparison { base: "HEAD".into(), ..Comparison::default() };
        let model = Model::of_host(patch.into(), "/r".into(), false, &comparison);
        Diff::new(&model, &comparison, "/r")
    }

    fn board(id: &str) -> Scene {
        let snapshot = json!({"board": id, "root": "/r", "opening": "one", "revision": 1, "objects": []});
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    fn step(board: &str, tile: &str) -> ReviewStep {
        ReviewStep { board: board.into(), tile: tile.into(), scope: Scope::default(), top: String::new(), swap: Swap::default() }
    }

    /// The tile whose action the undo or redo takes, left as if git did it.
    fn replay(edits: &mut Edits, scene: &Scene, direction: Replay) -> Option<String> {
        edits.queue_replay(direction);
        assert!(edits.next_queued_edit(scene).is_none(), "the host has no part in it");
        let replay = edits.take_review_replay()?;
        let tile = replay.review.tile.clone();
        edits.finish_review(Some(replay), Some(step(&scene.board, &tile)));
        Some(tile)
    }

    /// `brd_one` with two shapes in these colors.
    fn shapes(first: &str, second: &str) -> Scene {
        let objects = [("obj_a", first), ("obj_b", second)].map(|(id, color)| json!({
            "id": id, "type": "shape", "z": 1, "rev": 1, "frame": {"x": 0, "y": 0, "w": 80, "h": 60},
            "props": {"kind": "rect", "color": color},
        }));
        let snapshot = json!({"board": "brd_one", "root": "/r", "opening": "one", "revision": 1, "objects": objects});
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    /// Colors both shapes blue on the host.
    fn color(edits: &mut Edits) {
        let mut selection = Selection::default();
        selection.toggle("obj_a");
        selection.toggle("obj_b");
        edits.queue_style(&selection, DrawingChange::Color(DrawingColor::Blue));
        edits.next_queued_edit(&shapes("red", "red")).unwrap();
        edits.finish(Ok(EditOutcome::Updated));
    }

    /// Every press comes while git still does the first, and the undo between them takes back the one before it.
    #[cfg(target_os = "linux")]
    #[test]
    fn quick_presses_are_all_done_in_their_order() {
        use super::super::{Availability, Launch, Source, open};
        use super::git::tests::{Repo, THREE, numbered};
        use easl_desktop::Link;
        use std::time::{Duration, Instant};

        async fn until(
            handle: gpui::WindowHandle<Viewer>, cx: &mut gpui::AsyncApp, what: &str, done: impl Fn(&Viewer) -> bool,
        ) {
            // Each of them is some thirty programs, which a busy machine takes its time for.
            let late = Instant::now() + Duration::from_secs(120);
            loop {
                let window: gpui::AnyWindowHandle = handle.into();
                window.update(cx, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
                if handle.update(cx, |viewer, _, _| done(viewer)).unwrap() {
                    return;
                }
                assert!(Instant::now() < late, "{what}");
                smol::Timer::after(Duration::from_millis(5)).await;
            }
        }

        let repo = Repo::new(&[("a.txt", &numbered(&[])), ("b.txt", "one\n"), ("c.txt", "one\n")]);
        repo.write("a.txt", &numbered(&THREE));
        repo.write("b.txt", "two\n");
        repo.write("c.txt", "two\n");
        gpui_platform::headless().run(move |cx| {
            let handle = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                open(Launch { source: Source::Reply(Default::default()), board: Some("brd_a".into()), no_recent: true }, window, cx)
            }).unwrap();
            handle.update(cx, |viewer, window, _| {
                viewer.updates = None;
                let snapshot = json!({"board": "brd_a", "root": repo.path(""), "opening": "one", "revision": 1, "objects": [{
                    "id": "obj_a", "type": "changes", "z": 1, "rev": 1, "frame": {"x": 0, "y": 0, "w": 600, "h": 400},
                    "props": {"base": "HEAD"},
                }]});
                let viewport = viewer.viewport(window);
                viewer.install(Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap()), viewport);
                viewer.availability = Availability::Live;
                viewer.camera = easl_desktop::Camera::default();
                viewer.changes.link = Some(Link::Socket("/unused".into()));
            }).unwrap();
            cx.spawn(async move |cx| {
                let busy = |viewer: &Viewer| {
                    let shown = viewer.changes.shown("obj_a").unwrap();
                    viewer.edits.changing("obj_a", shown).map(|(at, _)| at).collect::<Vec<_>>()
                };
                until(handle, cx, "the diff was not read", |viewer| viewer.changes.shown("obj_a").is_some()).await;
                handle.update(cx, |viewer, window, cx| {
                    let seen = viewer.changes.shown("obj_a").unwrap().clone();
                    for at in [(0, Some(0)), (1, None), (1, None), (2, None)] {
                        viewer.press_change("obj_a", Action::Stage, &seen, at, window, cx);
                    }
                    viewer.replay_board_edit(Replay::Undo);
                    viewer.press_change("obj_a", Action::Stage, &seen, (0, Some(2)), window, cx);
                    assert_eq!(busy(viewer), [(0, Some(0)), (1, None), (2, None), (0, Some(2))]);
                }).unwrap();
                let said = std::cell::RefCell::new(Vec::new());
                until(handle, cx, "git did not do them all", |viewer| {
                    said.borrow_mut().extend(viewer.edits.notice.clone());
                    !viewer.edits.reviewing() && busy(viewer).is_empty()
                }).await;
                let refused = said.take().into_iter().find(|said| !matches!(said.as_ref(), "Staged." | "Undone."));
                assert_eq!(refused, None);
                assert_eq!(repo.status(), "MM a.txt\nM  b.txt\n M c.txt\n");
                assert_eq!(repo.git(&["show", ":a.txt"]), numbered(&[THREE[0], THREE[2]]));
                cx.update(|cx| cx.quit());
            }).detach();
        });
    }

    #[test]
    fn a_redo_by_git_can_be_undone_even_if_an_edit_landed_meanwhile() {
        let one = board("brd_one");
        for dropped in [false, true] {
            let mut edits = Edits::default();
            edits.finish_review(None, Some(step("brd_one", "tile")));
            assert_eq!(replay(&mut edits, &one, Replay::Undo).as_deref(), Some("tile"));
            edits.queue_replay(Replay::Redo);
            edits.next_queued_edit(&one);
            let redo = edits.take_review_replay().unwrap();
            color(&mut edits);
            if dropped {
                edits.reset("Disconnected");
                color(&mut edits);
            }
            edits.finish_review(Some(redo), Some(step("brd_one", "tile")));
            assert_eq!(replay(&mut edits, &one, Replay::Undo).as_deref(), Some("tile"));
            edits.queue_replay(Replay::Undo);
            assert!(edits.next_queued_edit(&shapes("blue", "blue")).is_some(), "it took the edit's own step, dropped: {dropped}");
        }
    }

    #[test]
    fn an_action_by_git_leaves_a_redo_that_the_host_still_answers_its_step() {
        let (red, blue) = (shapes("red", "red"), shapes("blue", "blue"));
        let mut edits = Edits::default();
        color(&mut edits);
        edits.queue_replay(Replay::Undo);
        edits.next_queued_edit(&blue).unwrap();
        edits.finish(Ok(EditOutcome::Updated));
        // Another viewer changed one of the shapes, which the redo skips.
        edits.queue_replay(Replay::Redo);
        edits.next_queued_edit(&shapes("red", "green")).unwrap();
        edits.finish_review(None, Some(step("brd_one", "tile")));
        edits.finish(Ok(EditOutcome::Updated));
        assert_eq!(edits.notice.as_deref(), Some("Redone. Skipped 1 changed on the host."));
        // Both can be undone, the later one first.
        edits.queue_replay(Replay::Undo);
        edits.next_queued_edit(&shapes("blue", "green")).expect("the undo of the color");
        edits.finish(Ok(EditOutcome::Updated));
        assert_eq!(replay(&mut edits, &red, Replay::Undo).as_deref(), Some("tile"));
    }

    #[test]
    fn a_discard_is_undone_on_its_own_board_even_after_a_reconnect() {
        let (one, two) = (board("brd_one"), board("brd_two"));
        let mut edits = Edits::default();
        for tile in ["first", "second"] {
            edits.begin_review();
            edits.finish_review(None, Some(step("brd_one", tile)));
        }
        edits.reset("Disconnected");
        assert_eq!(replay(&mut edits, &two, Replay::Undo), None);
        assert_eq!(edits.notice.as_deref(), Some("Nothing to undo."));
        assert_eq!(replay(&mut edits, &one, Replay::Undo).as_deref(), Some("second"));
        assert_eq!(replay(&mut edits, &one, Replay::Undo).as_deref(), Some("first"));
        assert_eq!(replay(&mut edits, &one, Replay::Undo), None);
        assert_eq!(replay(&mut edits, &one, Replay::Redo).as_deref(), Some("first"));
        assert_eq!(replay(&mut edits, &two, Replay::Redo), None);
    }

    /// The host keeps everyone's changes, but not what git did: each is undone in its turn.
    #[test]
    fn what_git_did_keeps_its_place_among_the_changes_of_the_board() {
        use easl_desktop::{LatestChange, LatestReplay};

        let at = |revision| {
            let mut one = board("brd_one");
            (one.revision, one.shared_undo) = (revision, true);
            one
        };
        let mut edits = Edits::default();
        // An agent's change makes revision 4, git stages, and another change makes revision 6.
        edits.install(&at(4));
        edits.finish_review(None, Some(step("brd_one", "tile")));
        edits.install(&at(6));
        let asks = |edits: &mut Edits, direction, revision| {
            edits.queue_replay(direction);
            let edit = edits.next_queued_edit(&at(revision)).expect("the host is asked first");
            let EditAction::Latest(LatestChange { redo, after, until, .. }) = edit.action else { panic!("{:?}", edit.action) };
            assert_eq!(redo, direction == Replay::Redo);
            (after, until)
        };
        let done = || Ok(EditOutcome::Latest(Some(LatestReplay { at: 1, did: "moved a note".into(), by: None, kept: 0, ends: Vec::new() })));
        let git = |edits: &mut Edits| {
            edits.finish(Ok(EditOutcome::Latest(None)));
            assert!(edits.next_queued_edit(&at(7)).is_none());
            let replay = edits.take_review_replay().expect("git is next");
            edits.finish_review(Some(replay), Some(step("brd_one", "tile")));
        };
        assert_eq!(asks(&mut edits, Replay::Undo, 6), (4, None));
        edits.finish(done());
        edits.install(&at(7));
        assert_eq!(asks(&mut edits, Replay::Undo, 7), (4, None));
        git(&mut edits);
        assert_eq!(asks(&mut edits, Replay::Undo, 7), (0, None));
        edits.finish(done());

        assert_eq!(asks(&mut edits, Replay::Redo, 8), (0, Some(4)));
        edits.finish(done());
        assert_eq!(asks(&mut edits, Replay::Redo, 9), (0, Some(4)));
        git(&mut edits);
        assert_eq!(asks(&mut edits, Replay::Redo, 9), (4, None));
        edits.finish(done());
        assert_eq!(asks(&mut edits, Replay::Undo, 10), (4, None));
    }

    #[test]
    fn an_undo_waits_for_the_action_before_it_and_a_refused_one_can_be_tried_again() {
        let one = board("brd_one");
        let mut edits = Edits::default();
        edits.begin_review();
        edits.queue_replay(Replay::Undo);
        assert!(edits.next_queued_edit(&one).is_none() && edits.take_review_replay().is_none());
        edits.finish_review(None, Some(step("brd_one", "older")));
        assert!(edits.next_queued_edit(&one).is_none());
        let undo = edits.take_review_replay().expect("the undo of the action that just ended");
        edits.finish_review(Some(undo), Some(step("brd_one", "older")));
        edits.finish_review(None, Some(step("brd_one", "newer")));
        for direction in [Replay::Undo, Replay::Redo] {
            edits.queue_replay(direction);
            edits.next_queued_edit(&one);
            let refused = edits.take_review_replay().expect("something to take back");
            assert_eq!(refused.review.tile, "newer");
            edits.finish_review(Some(refused), None);
            assert_eq!(replay(&mut edits, &one, direction).as_deref(), Some("newer"), "it is still next in line");
        }
    }

    #[test]
    fn a_step_refused_twice_lets_the_same_press_go_on_and_stays_for_later() {
        let one = board("brd_one");
        let mut edits = Edits::default();
        for tile in ["oldest", "older", "newer"] {
            edits.finish_review(None, Some(step("brd_one", tile)));
        }
        // Redo takes what was undone last.
        for (direction, [first, second, third]) in
            [(Replay::Undo, ["newer", "older", "oldest"]), (Replay::Redo, ["older", "newer", "oldest"])]
        {
            let next = |edits: &mut Edits| {
                edits.next_queued_edit(&one);
                edits.take_review_replay()
            };
            // The first refusal is all that this press does.
            edits.queue_replay(direction);
            let refused = next(&mut edits).unwrap();
            assert_eq!(refused.review.tile, first);
            edits.finish_review(Some(refused), None);
            assert!(next(&mut edits).is_none());
            // The next press tries it again, and then the one after it, which is refused for the first time.
            edits.queue_replay(direction);
            for tile in [first, second] {
                let refused = next(&mut edits).unwrap();
                assert_eq!(refused.review.tile, tile);
                edits.finish_review(Some(refused), None);
            }
            assert!(next(&mut edits).is_none());
            // Past both of them, and then nothing is left to go on to.
            for last in [Some(third), None] {
                edits.queue_replay(direction);
                for tile in [first, second] {
                    let refused = next(&mut edits).unwrap();
                    assert_eq!(refused.review.tile, tile);
                    edits.notice = Some("File changed.".into());
                    edits.finish_review(Some(refused), None);
                }
                let done = next(&mut edits);
                assert_eq!(done.as_ref().map(|replay| replay.review.tile.as_str()), last);
                match done {
                    Some(done) => edits.finish_review(Some(done), Some(step("brd_one", third))),
                    None => assert_eq!(edits.notice.as_deref(), Some("File changed.")),
                }
            }
            // Both are still there, in their order.
            assert_eq!(replay(&mut edits, &one, direction).as_deref(), Some(first));
            assert_eq!(replay(&mut edits, &one, direction).as_deref(), Some(second));
        }
    }

    #[test]
    fn viewed_files_show_at_once_and_reach_the_board_one_edit_at_a_time() {
        let viewed = |files: &[&str]| files.iter().map(|file| ((*file).to_owned(), "00".to_owned())).collect::<Viewed>();
        let snapshot = json!({"board": "brd_one", "root": "/r", "opening": "one", "revision": 1, "objects": [{
            "id": "obj_c", "type": "changes", "z": 1, "rev": 7, "frame": {"x": 0, "y": 0, "w": 80, "h": 60},
            "props": {"viewed": {"a": "00", "odd": 3}},
        }]});
        let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        assert_eq!(scene.object("obj_c").unwrap().comparison.as_deref().unwrap().viewed, viewed(&["a"]));
        let mut edits = Edits::default();
        let sent = |edits: &mut Edits| match edits.next_queued_edit(&scene).unwrap().action {
            EditAction::Review { rev: 7, change: ReviewChange::Viewed(viewed), .. } => viewed,
            other => panic!("{other:?}"),
        };
        edits.queue_review("obj_c", ReviewChange::Viewed(viewed(&["a", "b"])));
        assert_eq!(sent(&mut edits), viewed(&["a", "b"]));
        assert_eq!(edits.viewed("obj_c"), Some(&viewed(&["a", "b"])));
        // Two more presses before the board has the first: it gets what the last one left.
        edits.queue_review("obj_c", ReviewChange::Viewed(viewed(&["b"])));
        edits.queue_review("obj_c", ReviewChange::Viewed(viewed(&[])));
        assert_eq!(edits.viewed("obj_c"), Some(&viewed(&[])));
        edits.finish(Ok(EditOutcome::Updated));
        assert_eq!(sent(&mut edits), viewed(&[]));
        edits.finish(Ok(EditOutcome::Updated));
        assert_eq!(edits.viewed("obj_c"), None);
    }

    #[test]
    fn selected_text_is_that_of_the_lines_without_their_numbers_and_signs() {
        let patch = "diff --git a/a b/a\nindex 1111111..2222222 100644\n--- a/a\n+++ b/a\n@@ -1,2 +1,2 @@\n one\n-two\n+\tthree\n";
        let model = Model::of_host(patch.into(), "/r".into(), false, &Comparison::default());
        let shown = Shown { number: 1, model, diff: diff(patch) };
        let text = |from, to, lines| {
            Picked { tile: String::new(), model: 1, hunk: (0, 0), from, to, lines, held: false, moved: true }.text(&shown)
        };
        assert_eq!(text((0, 1), (1, 2), false), "ne\ntw");
        assert_eq!(text((1, 2), (0, 1), false), "ne\ntw", "dragged upwards");
        assert_eq!(text((1, 0), (2, 0), true), "two\n    three");
    }

    #[test]
    fn only_the_chord_confirms_a_discard() {
        let key = |chord: &'static str| ChangesKey::of(&KeyDownEvent {
            native_key_code: None,
            keystroke: Keystroke::parse(chord).unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        assert_eq!(key("r"), Some(ChangesKey::Act(Action::Discard, false)));
        assert_eq!(key("shift-r"), Some(ChangesKey::Act(Action::Discard, true)));
        assert_eq!((key("ctrl-backspace"), key("cmd-backspace")), (Some(ChangesKey::Confirm), Some(ChangesKey::Confirm)));
        for other in ["backspace", "ctrl-shift-backspace", "alt-backspace", "ctrl-r", "ctrl-s", "alt-u"] {
            assert_eq!(key(other), None, "{other}");
        }
    }
}
