//! Stage, Unstage and Discard on changes tiles: the buttons in a diff's headers, the keys of the
//! tile that has the keyboard, and their undo.

#[path = "changes_git.rs"]
mod git;
pub(super) use git::{Action, header_name, unquoted};

use super::canvas_edit::{Replay, ReviewReplay};
use super::changes_tiles::ChangesTiles;
use super::code_tiles::Layout;
use super::{Keys, Tool, Viewer};
use crate::answering::typed_key;
use easl_desktop::{BoardObject, CodeHost, Kind, Scene};
use git::{Model, Refused, Scope, Status, Swap};
use gpui::{Context, KeyDownEvent, Window};
use smol::channel::{self, Receiver};
use std::{collections::HashMap, future::Future, sync::Arc};

/// How many tiles' diffs git reads at once.
const PARALLEL: usize = 2;
/// A tile narrower than this has no room for its headers' buttons, nor then for the question of a
/// Discard, so it does not take the keyboard either.
pub(super) const BUTTONS_WIDTH: f64 = 240.;

/// An action that git did, which the viewer undoes.
pub(super) struct ReviewStep {
    pub board: String,
    tile: String,
    rev: u64,
    scope: Scope,
    top: String,
    swap: Swap,
}

#[derive(Default)]
struct Tile {
    rev: u64,
    scope: Option<Scope>,
    /// What git has of the diff, and its number among those read.
    model: Option<(u64, Arc<Model>)>,
    reading: Option<u64>,
    failed: bool,
    /// The preview last compared with the model, and whether both have the same diff.
    checked: Option<(u64, bool)>,
    retried: bool,
    /// The rows of the diff that the preview has.
    total: usize,
    /// The hunk that the keys act on: its file, and its place there.
    current: Option<(String, usize)>,
    /// Bring the current hunk into view once the tile has read its diff again.
    reveal: bool,
}

impl Tile {
    /// What git has of the diff that shows.
    fn model(&self) -> Option<(u64, &Arc<Model>)> {
        let (number, model) = self.model.as_ref()?;
        self.checked.is_some_and(|(_, same)| same).then_some((*number, model))
    }

    /// The hunk now at the current one's place, or the next one if its file went.
    fn current(&self, model: &Model) -> Option<(usize, usize)> {
        let (path, hunk) = self.current.as_ref()?;
        if let Some(file) = model.files.iter().position(|file| file.path() == path && file.hunks() != 0) {
            return Some((file, (*hunk).min(model.files[file].hunks() - 1)));
        }
        model.hunks().find(|&(file, _)| model.files[file].path() > path.as_str()).or_else(|| model.hunks().last())
    }

    fn pick(&mut self, model: &Model, (file, hunk): (usize, usize)) {
        self.current = Some((model.files[file].path().to_owned(), hunk));
    }
}

/// The Discard button that reads `Discard?`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Question {
    tile: String,
    model: u64,
    file: usize,
    hunk: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Input {
    Click,
    /// `r`, which text can hold: it only ever asks.
    Key,
}

/// What a header row of a diff shows and offers.
pub(super) struct Mark {
    pub model: u64,
    pub file: usize,
    pub hunk: Option<usize>,
    /// The name of the file that the buttons act on, in its own header.
    pub name: Option<String>,
    /// Stage, or Unstage once all of it is staged.
    pub index: Option<Action>,
    pub discard: bool,
    pub state: Option<&'static str>,
    pub current: bool,
    pub asked: bool,
}

#[derive(Default)]
pub(super) struct Review {
    tiles: HashMap<String, Tile>,
    reads: u64,
    /// The tile that has the keyboard, while it stays the one selected.
    keys: Option<String>,
    question: Option<Question>,
    running: Option<Receiver<()>>,
    /// Buttons came back, maybe under the pointer. GPUI draws them hovered then without noting it, so it
    /// does not draw them again when the pointer leaves: its next move does.
    pub(super) redrawn: bool,
}

impl Review {
    pub(super) fn leave(&mut self) {
        self.keys = None;
        self.question = None;
    }

    pub(super) fn drop_question(&mut self) -> bool {
        self.question.take().is_some()
    }

    pub(super) fn forget(&mut self, id: &str) {
        self.tiles.remove(id);
    }

    /// The action under way ends before the viewer does.
    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        let running = self.running.take();
        async move {
            if let Some(running) = running {
                let _ = running.recv().await;
            }
        }
    }

    pub(super) fn mark(&self, id: &str, row: usize, keys: bool) -> Option<Mark> {
        let tile = self.tiles.get(id)?;
        let (number, model) = tile.model()?;
        let (file, hunk) = model.header(row)?;
        let offers = |action| model.offers(file, hunk, action, tile.total);
        let target = Question { tile: id.to_owned(), model: number, file, hunk };
        Some(Mark {
            model: number,
            file,
            hunk,
            name: hunk.is_none().then(|| model.files[file].name()),
            index: [Action::Stage, Action::Unstage].into_iter().find(|&action| offers(action)),
            discard: offers(Action::Discard),
            state: hunk.and_then(|hunk| match model.files[file].status[hunk] {
                Status::Unstaged => None,
                Status::Partial => Some("partly staged"),
                Status::Staged => Some("staged"),
                Status::Committed => Some("committed"),
            }),
            current: keys && self.keys.as_deref() == Some(id)
                && hunk.is_some_and(|hunk| tile.current(model) == Some((file, hunk))),
            asked: self.question.as_ref() == Some(&target),
        })
    }

    /// Keeps what git has of `object`'s diff in step with the preview that its tile shows.
    pub(super) fn follow(
        &mut self, changes: &mut ChangesTiles, scene: &Scene, object: &BoardObject, layout: Layout,
        window: &mut Window, cx: &mut Context<Viewer>,
    ) {
        let Some(comparison) = object.comparison.as_deref().filter(|comparison| !comparison.commits) else { return };
        let id = &object.id;
        let Some((edition, windows)) = changes.held_windows(id) else { return };
        let tile = self.tiles.entry(id.clone()).or_default();
        if tile.rev != object.rev {
            *tile = Tile { rev: object.rev, current: tile.current.take(), ..Tile::default() };
        }
        let windows: Vec<_> = windows.collect();
        if let Some((_, model)) = &tile.model
            && tile.checked.is_none_or(|(checked, _)| checked != edition)
        {
            let same = windows.iter().all(|window| model.shows(window));
            tile.total = windows[0].total;
            tile.checked = Some((edition, same));
            if same {
                self.redrawn = true;
                tile.retried = false;
            } else if !changes.reloading(id) && !std::mem::replace(&mut tile.retried, true) {
                // The files changed between the two reads: once more, both.
                tile.model = None;
                changes.reload(id);
            }
        }
        if let Some((_, model)) = tile.model.as_ref().filter(|_| tile.checked == Some((edition, true)))
            && !changes.reloading(id)
        {
            let model = model.clone();
            if tile.current.is_none() && self.keys.as_ref() == Some(id) {
                let top = changes.offset(id).unwrap_or(0.);
                let seen = |&(file, hunk): &(usize, usize)| {
                    let row = model.header_row(file, hunk) as f64;
                    (top..top + layout.count as f64).contains(&row)
                };
                let Some(first) = model.hunks().find(seen).or_else(|| model.hunks().next()) else { return };
                tile.pick(&model, first);
                tile.reveal = true;
            }
            if std::mem::take(&mut tile.reveal)
                && let Some((file, hunk)) = tile.current(&model)
            {
                changes.show_rows(id, model.rows(file, Some(hunk)), layout.count);
            }
            return;
        }
        let reading = self.tiles.values().filter(|tile| tile.reading.is_some()).count();
        let tile = self.tiles.get_mut(id).unwrap();
        if tile.model.is_some() || tile.reading.is_some() || tile.failed || reading >= PARALLEL {
            return;
        }
        let Some(host) = changes.link.as_ref().and_then(CodeHost::of) else { return };
        let tree = changes.held_windows(id).into_iter().flat_map(|(_, windows)| windows)
            .find_map(|window| window.changes.as_ref()).map_or("", |changes| changes.worktree());
        let scope = Scope::new(&scene.root, comparison, tree);
        self.reads += 1;
        let read = self.reads;
        tile.reading = Some(read);
        tile.scope = Some(scope.clone());
        let id = id.clone();
        let work = cx.background_executor().spawn(async move { git::read(&host, &scope).await });
        cx.spawn_in(window, async move |this, cx| {
            let model = work.await;
            let _ = this.update(cx, |viewer, cx| {
                // Tiles whose turn waits for this one read next.
                cx.notify();
                if let Some(tile) = viewer.review.tiles.get_mut(&id).filter(|tile| tile.reading == Some(read)) {
                    tile.reading = None;
                    tile.failed = model.is_none();
                    tile.checked = None;
                    tile.model = model.map(|model| (read, Arc::new(model)));
                }
            });
        })
        .detach();
        self.tiles.retain(|id, _| changes.held_windows(id).is_some());
    }
}

impl Viewer {
    /// The changes tile that has the keyboard.
    pub(super) fn changes_keys(&self) -> Option<&str> {
        self.review.keys.as_deref().filter(|&id| {
            self.selection.single() == Some(id) && self.tool == Tool::Select && !self.drawer
                && matches!(self.answering.keys(), Keys::Browse)
        })
    }

    fn changes_layout(&self, id: &str) -> Option<Layout> {
        let object = self.scene.as_ref()?.object(id).filter(|object| object.kind == Kind::Changes)?;
        Layout::new(object, self.camera.screen_frame(object.frame), self.camera.zoom())
            .filter(|layout| layout.rows.w >= BUTTONS_WIDTH * layout.scale)
    }

    /// A press in a diff's header gives its tile the keyboard, at that hunk.
    pub(super) fn enter_changes(
        &mut self, id: &str, model: u64, at: Option<(usize, usize)>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        if self.changes_keys() != Some(id) {
            self.leave_tile(window, cx);
            self.selection.select(id);
            self.edits.stroke_notice = None;
            self.acknowledge_selection(false, cx);
            self.review.keys = Some(id.to_owned());
        }
        if let Some(tile) = self.review.tiles.get_mut(id)
            && let Some((_, shown)) = tile.model.clone().filter(|(number, _)| *number == model)
            && let Some(at) = at
        {
            tile.pick(&shown, at);
        }
        cx.notify();
    }

    /// A press of a header's button. `model` is the reading of git that drew it.
    pub(super) fn press_change(
        &mut self, id: &str, action: Action, (model, file, hunk): (u64, usize, Option<usize>),
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        self.enter_changes(id, model, hunk.map(|hunk| (file, hunk)), window, cx);
        self.change(id, action, (model, file, hunk), Input::Click, window, cx);
    }

    fn change(
        &mut self, id: &str, action: Action, (number, file, hunk): (u64, usize, Option<usize>), input: Input,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        let target = Question { tile: id.to_owned(), model: number, file, hunk };
        let asked = self.review.question.take() == Some(target.clone());
        cx.notify();
        if self.edits.reviewing() {
            return;
        }
        let Some(board) = self.edit_scene().map(|scene| scene.board.clone()) else {
            self.edits.notice = Some("Board editing is unavailable.".into());
            return;
        };
        let Some(tile) = self.review.tiles.get(id) else { return };
        let Some((_, model)) = tile.model().filter(|(shown, _)| *shown == number) else { return };
        if !model.offers(file, hunk, action, tile.total) {
            self.edits.notice = Some(match action {
                Action::Stage => "Already staged.",
                Action::Unstage => "Not staged.",
                Action::Discard => "Nothing uncommitted here.",
            }.into());
            return;
        }
        let Some(request) = model.request(file, hunk, action) else {
            self.edits.notice = Some("Use the whole file.".into());
            return;
        };
        if action == Action::Discard && !(asked && input == Input::Click) {
            self.review.question = Some(target);
            return;
        }
        let (scope, rev, top) = (tile.scope.clone().unwrap(), tile.rev, model.top.clone());
        let origin = Origin { board, tile: id.to_owned(), rev, scope, top, done: match action {
            Action::Stage => "Staged.",
            Action::Unstage => "Unstaged.",
            Action::Discard => "Discarded.",
        } };
        self.edits.begin_review();
        self.run_change(origin, request, None, window, cx);
    }

    /// Starts the undo or redo that the history came to.
    pub(super) fn replay_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(replay) = self.edits.take_review_replay() else { return };
        let review = &replay.review;
        if self.scene.as_ref().is_none_or(|scene| scene.board != review.board) {
            self.edits.cancel_review();
            return;
        }
        let origin = Origin {
            board: review.board.clone(),
            tile: review.tile.clone(),
            rev: review.rev,
            scope: review.scope.clone(),
            top: review.top.clone(),
            done: if replay.direction == Replay::Undo { "Undone." } else { "Redone." },
        };
        let request = review.swap.request();
        self.run_change(origin, request, Some(replay), window, cx);
    }

    fn run_change(
        &mut self, origin: Origin, request: git::Request, replay: Option<ReviewReplay>,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        let Some(host) = self.changes.link.as_ref().and_then(CodeHost::of) else {
            self.edits.cancel_review();
            return;
        };
        let (send, receive) = channel::bounded(1);
        let (ended, running) = channel::bounded(1);
        self.review.running = Some(running);
        let scope = origin.scope.clone();
        // On its own, so that closing the board does not stop git halfway.
        cx.background_executor().spawn(async move {
            let _ = send.try_send(git::act(&host, &scope, request).await);
            drop::<channel::Sender<()>>(ended);
        }).detach();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = receive.recv().await else { return };
            let _ = this.update(cx, |viewer, cx| viewer.finish_change(origin, replay, done, cx));
        })
        .detach();
    }

    /// What git did is in the history before anything is read again.
    fn finish_change(
        &mut self, origin: Origin, replay: Option<ReviewReplay>, done: Result<Swap, Refused>, cx: &mut Context<Self>,
    ) {
        let Origin { board, tile: id, rev, scope, top, done: said } = origin;
        self.review.running = None;
        self.edits.notice = Some(done.as_ref().err().map_or(said, |refused| refused.notice(replay.is_some())).into());
        let step = done.ok().map(|swap| {
            ReviewStep { board: board.clone(), tile: id.clone(), rev, scope, top: top.clone(), swap }
        });
        self.edits.finish_review(replay, step);
        if self.scene.as_ref().is_some_and(|scene| scene.board == board) {
            self.review.question = None;
            for (other, tile) in &mut self.review.tiles {
                if *other == id && tile.rev == rev {
                    tile.reveal = true;
                } else if tile.model.as_ref().is_some_and(|(_, model)| model.top != top) {
                    continue;
                }
                *tile = Tile {
                    rev: tile.rev,
                    total: tile.total,
                    current: tile.current.take(),
                    reveal: tile.reveal,
                    ..Tile::default()
                };
                self.changes.reload(other);
            }
        }
        self.drain_edits();
        cx.notify();
    }

    /// Whether a key leaves the question of a Discard standing: `r` asks again, and the confirming
    /// chord answers. Any other drops it.
    pub(super) fn answers_discard(&self, event: &KeyDownEvent) -> bool {
        self.changes_keys().is_some()
            && matches!(ChangesKey::of(event), Some(ChangesKey::Confirm | ChangesKey::Act(Action::Discard)))
    }

    /// Takes a key for the changes tile that has the keyboard, or Enter to give it to the one selected.
    pub(super) fn changes_key(
        &mut self, event: &KeyDownEvent, held: bool, window: &mut Window, cx: &mut Context<Self>,
    ) -> bool {
        if !self.keyboard.is_focused(window) || self.drag.is_some() || self.space_down {
            return false;
        }
        let Some(key) = ChangesKey::of(event) else { return false };
        let Some(id) = self.changes_keys().map(str::to_owned) else {
            if key != ChangesKey::Open || held || self.drawer || self.tool != Tool::Select
                || !matches!(self.answering.keys(), Keys::Browse)
            {
                return false;
            }
            let Some(id) = self.selection.single().map(str::to_owned) else { return false };
            if self.changes_layout(&id).is_none() || self.changes.held_windows(&id).is_none() {
                return false;
            }
            cx.stop_propagation();
            self.latch_key();
            self.review.keys = Some(id);
            cx.notify();
            return true;
        };
        cx.stop_propagation();
        if held && !matches!(key, ChangesKey::Hunk(_) | ChangesKey::File(_)) {
            return true;
        }
        if key == ChangesKey::Leave {
            self.review.leave();
            cx.notify();
            return true;
        }
        let tile = self.review.tiles.get_mut(&id);
        let refused = match &tile {
            None => Some("Both sides are commits."),
            Some(tile) => tile.failed.then_some("Git can't act on this diff."),
        };
        let Some((tile, (number, model))) = tile.and_then(|tile| {
            let shown = tile.model().map(|(number, model)| (number, model.clone()))?;
            Some((tile, shown))
        }) else {
            if let Some(refused) = refused.filter(|_| matches!(key, ChangesKey::Act(_))) {
                self.edits.notice = Some(refused.into());
                cx.notify();
            }
            return true;
        };
        let current = tile.current(&model);
        match key {
            ChangesKey::Hunk(forward) => {
                let mut hunks = model.hunks();
                let next = match current {
                    None => hunks.next(),
                    Some(at) if forward => hunks.find(|&hunk| hunk > at).or(current),
                    Some(at) => hunks.rfind(|&hunk| hunk < at).or(current),
                };
                if let Some(next) = next {
                    tile.pick(&model, next);
                    tile.reveal = true;
                }
            }
            ChangesKey::File(forward) => {
                let mut hunks = model.hunks().filter(|&(_, hunk)| hunk == 0);
                let next = match current {
                    None => hunks.next(),
                    Some((at, _)) if forward => hunks.find(|&(file, _)| file > at).or(current),
                    Some((at, _)) => hunks.rfind(|&(file, _)| file < at).or(current),
                };
                if let Some(next) = next {
                    tile.pick(&model, next);
                    tile.reveal = true;
                }
            }
            ChangesKey::Open => {
                if let Some((file, hunk)) = current
                    && let Some(line) = model.line(file, hunk)
                {
                    self.open_code_at(model.files[file].path(), line, Some(&model.top), window, cx);
                }
            }
            ChangesKey::Act(action) => {
                let Some((file, hunk)) = current else { return true };
                tile.reveal = true;
                self.change(&id, action, (number, file, Some(hunk)), Input::Key, window, cx);
            }
            ChangesKey::Confirm => {
                // Discard only what the user can see asked about.
                if let Some(question) = self.review.question.clone().filter(|question| question.tile == id && question.model == number)
                    && let (Some(top), Some(layout)) = (self.changes.offset(&id), self.changes_layout(&id))
                {
                    let row = question.hunk.map_or(model.rows(question.file, None).start, |hunk| model.header_row(question.file, hunk)) as f64;
                    if (top - 0.5..top + layout.count as f64).contains(&row) {
                        self.change(&id, Action::Discard, (number, question.file, question.hunk), Input::Click, window, cx);
                    } else if let Some(tile) = self.review.tiles.get_mut(&id) {
                        tile.reveal = true;
                    }
                }
            }
            ChangesKey::Leave => unreachable!("handled above"),
        }
        cx.notify();
        true
    }
}

/// Which tile asked git for something, and what the notice says once it is done.
struct Origin {
    board: String,
    tile: String,
    rev: u64,
    scope: Scope,
    top: String,
    done: &'static str,
}

/// The keys of a changes tile, as Swift's `ChangesKey` has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChangesKey {
    /// The next hunk, or with false the one before.
    Hunk(bool),
    File(bool),
    Open,
    Act(Action),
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
            ("j", true) | ("]", false) => Self::File(true),
            ("k", true) | ("[", false) => Self::File(false),
            ("enter", false) => Self::Open,
            ("s", false) => Self::Act(Action::Stage),
            ("u", false) => Self::Act(Action::Unstage),
            ("r", false) => Self::Act(Action::Discard),
            ("escape", false) => Self::Leave,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::canvas_edit::{Edits, Selection};
    use easl_desktop::{DrawingChange, DrawingColor, EditOutcome};
    use gpui::Keystroke;
    use serde_json::json;

    fn board(id: &str) -> Scene {
        let snapshot = json!({"board": id, "root": "/r", "opening": "one", "revision": 1, "objects": []});
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    fn step(board: &str, tile: &str) -> ReviewStep {
        ReviewStep { board: board.into(), tile: tile.into(), rev: 1, scope: Scope::default(), top: String::new(), swap: Swap::default() }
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
    fn only_the_chord_confirms_a_discard() {
        let key = |chord: &'static str| ChangesKey::of(&KeyDownEvent {
            native_key_code: None,
            keystroke: Keystroke::parse(chord).unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        assert_eq!(key("r"), Some(ChangesKey::Act(Action::Discard)));
        assert_eq!((key("ctrl-backspace"), key("cmd-backspace")), (Some(ChangesKey::Confirm), Some(ChangesKey::Confirm)));
        for other in ["backspace", "ctrl-shift-backspace", "alt-backspace", "ctrl-r", "shift-r", "ctrl-s", "alt-u"] {
            assert_eq!(key(other), None, "{other}");
        }
    }
}
