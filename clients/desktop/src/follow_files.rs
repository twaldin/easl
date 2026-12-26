use super::{CodeTiles, Entry, Viewer, ZoomText, pixels};
use crate::viewer::{TILE_HEADER, short_line};
use crate::palette::{HAIRLINE, HIGHLIGHT, INK, MUTED, RAISED, rgb};
use easl_desktop::{BatchEdit, BoardObject, EditAction, FollowPlace, Scene, follow_history, reaim_follow_file};
use gpui::{Context, Div, MouseButton, Task, div, prelude::*, px};
use std::time::{Duration, Instant};

/// How high the strip is at 100%.
pub(in crate::viewer) const STRIP: f64 = 22.;
const HOLD: Duration = Duration::from_secs(10);
pub(super) const FLASH: Duration = Duration::from_secs(3);

pub(super) struct Reading {
    pub title: String,
    pub history: Vec<FollowPlace>,
    until: Option<Instant>,
    wake: Option<(Instant, Task<()>)>,
    pub flash: Option<Instant>,
    board: String,
    history_rev: Option<u64>,
    history_task: Option<Task<()>>,
}

impl Reading {
    pub(super) fn new(object: &BoardObject, board: &str) -> Self {
        Self {
            title: object.title().to_owned(), history: Vec::new(), until: None, wake: None, flash: None,
            board: board.to_owned(), history_rev: None, history_task: None,
        }
    }

    pub(super) fn interact(&mut self) {
        self.until = Some(Instant::now() + HOLD);
    }

    pub(super) fn held_until(&self) -> Option<Instant> {
        self.until.filter(|&until| until > Instant::now())
    }

    pub(super) fn resume(&mut self) {
        self.until = None;
    }
}

pub(super) fn strip(
    object: &BoardObject, places: &[FollowPlace], held: bool, aim: (&str, Option<[usize; 2]>), zoom: f32,
    cx: &Context<Viewer>,
) -> Div {
    let px = |length: f32| px(length * zoom);
    let tile: gpui::SharedString = object.id.clone().into();
    let strip = div().id(tile.clone()).size_full().px(px(8.)).gap(px(4.)).flex().items_center().overflow_x_scroll()
        .text_size(px(11.))
        .children(held.then(|| {
            let id = tile.clone();
            div().flex_none().cursor_pointer().text_color(rgb(INK)).px(px(4.)).rounded(px(2.))
                .hover(|row| row.bg(rgb(HIGHLIGHT))).child(ZoomText::new("Live ›", zoom))
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _, _, cx| {
                    cx.stop_propagation();
                    viewer.code.refresh(&id);
                    cx.notify();
                }))
        }))
        .children(places.iter().map(|place| {
            let path = place.path.rsplit(['/', '\\']).next().unwrap_or(&place.path);
            let range = place.range.map_or_else(String::new, |[start, end]| {
                if start == end { format!(":{start}") } else { format!(":{start}–{end}") }
            });
            let label = format!("{}{path}{range}", if place.edited { "✎ " } else { "" });
            let active = *place.path == *aim.0 && place.range == aim.1;
            let id = tile.clone();
            let place = place.clone();
            div().flex_none().max_w(px(184.)).px(px(4.)).truncate().rounded(px(2.)).cursor_pointer()
                .text_color(rgb(if active { INK } else { MUTED }))
                .hover(|row| row.bg(rgb(HIGHLIGHT))).child(ZoomText::new(short_line(&label), zoom))
                .on_mouse_down(MouseButton::Left, cx.listener(move |viewer, _, _, cx| {
                    cx.stop_propagation();
                    viewer.pick_follow_place(&id, &place, cx);
                }))
        }));
    div().absolute().left_0().right_0().mx(gpui::px(1.)).top(pixels(1. + TILE_HEADER * f64::from(zoom)))
        .h(pixels(STRIP * f64::from(zoom))).overflow_hidden().border_b_1().border_color(rgb(HAIRLINE))
        .bg(rgb(RAISED)).child(strip)
}

impl Entry {
    pub(super) fn held(&self) -> bool {
        self.windows[0].is_some() && self.follow.as_ref().and_then(|reading| reading.held_until()).is_some()
    }
}

impl CodeTiles {
    pub(in crate::viewer) fn follow_title(&self, object: &BoardObject) -> Option<&str> {
        object.followed_terminal()?;
        let entry = self.entries.get(&object.id)?;
        (entry.version.0 != object.rev && entry.held()).then_some(entry.follow.as_ref()?.title.as_str())
    }

    pub(in crate::viewer) fn follow_interaction(&mut self, id: &str, rev: u64) -> u64 {
        if let Some(entry) = self.entries.get_mut(id)
            && let Some(reading) = &mut entry.follow
            && entry.windows[0].is_some()
        {
            reading.interact();
            return entry.version.0;
        }
        rev
    }

    pub(super) fn prepare_follow(&mut self, object: &BoardObject, cx: &Context<Viewer>) -> bool {
        let Some((link_id, epoch, _)) = self.scope.as_ref() else { return false; };
        let scope = (*link_id, *epoch);
        let Some(entry) = self.entries.get_mut(&object.id) else { return false };
        let Some(reading) = &mut entry.follow else { return false };
        let now = Instant::now();
        let outdated = entry.version.0 != object.rev;
        let hold = reading.held_until().filter(|_| outdated);
        let flash = reading.flash.filter(|&at| at > now && object.follow_edits().is_some());
        if let Some(until) = hold.into_iter().chain(flash).min()
            && reading.wake.as_ref().is_none_or(|(wake, _)| *wake <= now)
        {
            let timer = cx.background_executor().timer(until - now);
            let id = object.id.clone();
            reading.wake = Some((until, cx.spawn(async move |this, cx| {
                timer.await;
                let _ = this.update(cx, |viewer, cx| {
                    if viewer.code.entries.get(&id).is_some_and(|entry| entry.seen == viewer.code.frame) {
                        cx.notify();
                    }
                });
            })));
        }
        if outdated && hold.is_none() {
            self.refresh(&object.id);
        } else if object.follow_history_present() && reading.history_rev != Some(object.rev)
            && let Some(link) = self.link.clone()
        {
            let (board, id, rev) = (reading.board.clone(), object.id.clone(), object.rev);
            reading.history_rev = Some(rev);
            reading.history_task = Some(cx.spawn(async move |this, cx| {
                let worker_id = id.clone();
                let work = cx.background_executor().spawn(async move {
                    follow_history(&link, &board, &worker_id, rev, std::future::pending()).await
                });
                if let Ok(history) = work.await {
                    let _ = this.update(cx, |viewer, cx| {
                        let code = &mut viewer.code;
                        if code.scope.as_ref().map(|(link, epoch, _)| (*link, *epoch)) == Some(scope)
                            && let Some(reading) = code.entries.get_mut(&id).and_then(|entry| entry.follow.as_mut())
                            && reading.history_rev == Some(rev)
                        {
                            reading.history = history;
                            cx.notify();
                        }
                    });
                }
            }));
        }
        hold.is_some()
    }
}

pub(in crate::viewer) fn follow_deletion(scene: &Scene, terminal: &str) -> Option<EditAction> {
    let mut ids = scene.objects.iter().filter(|tile| tile.followed_terminal() == Some(terminal)).map(|tile| &tile.id);
    let first = ids.next()?.clone();
    let Some(second) = ids.next() else { return Some(EditAction::Delete { id: first }); };
    let ids = [first, second.clone()].into_iter().chain(ids.cloned()).collect();
    Some(EditAction::Batch { rev: scene.revision, edit: BatchEdit::Delete { ids } })
}

impl Viewer {
    pub(in crate::viewer) fn follow_terminal(&self) -> Option<&BoardObject> {
        if self.drawer || self.draining_current_board() || self.edits.busy() { return None; }
        self.follow_terminal_in(crate::viewer::editable(&self.availability, &self.scene)?)
    }

    fn follow_terminal_in<'a>(&self, scene: &'a Scene) -> Option<&'a BoardObject> {
        scene.terminal(self.terminals.typing().or_else(|| self.selection.single())?)
    }

    pub(in crate::viewer) fn toggle_follow_files(&mut self) {
        if self.edits.busy() { return; }
        let Some(scene) = self.edit_scene() else { return };
        let Some(terminal) = self.follow_terminal_in(scene) else { return };
        let enabled = !terminal.terminal_follows;
        // easld closes the terminal's follow mode in the same undo step when its tile is deleted.
        let action = if enabled { None } else { follow_deletion(scene, &terminal.id) }
            .unwrap_or_else(|| EditAction::FollowFiles { id: terminal.id.clone(), rev: terminal.rev, enabled });
        let (epoch, id) = (scene.epoch, terminal.id.clone());
        let edit = self.edits.follow_files(epoch, id, enabled, action);
        self.send_edit(edit);
    }

    fn pick_follow_place(&mut self, id: &str, place: &FollowPlace, cx: &mut Context<Self>) {
        let Some(scene) = self.edit_scene() else { return };
        let Some(tile) = scene.object(id).filter(|tile| tile.followed_terminal().is_some()) else { return };
        let Some(link) = self.code.link.clone() else { return };
        let Some(opening) = scene.opening.clone() else { return };
        let (board, rev, id, place) = (scene.board.clone(), tile.rev, id.to_owned(), place.clone());
        let epoch = scene.epoch;
        if let Some(reading) = self.code.entries.get_mut(&id).and_then(|entry| entry.follow.as_mut()) {
            reading.resume();
        }
        let task = cx.background_executor().spawn(async move {
            reaim_follow_file(&link, &board, &opening, &id, rev, &place).await
        });
        cx.spawn(async move |this, cx| {
            if task.await.is_err() {
                let _ = this.update(cx, |viewer, cx| {
                    if viewer.scene.as_ref().is_none_or(|scene| scene.epoch != epoch) { return; }
                    viewer.edits.notice = Some("Place unavailable".into());
                    cx.notify();
                });
            }
        }).detach();
    }
}
