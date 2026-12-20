use super::{Availability, Viewer, board_tabs::BoardKey, nav_history};
use crate::palette::STALE;
use easl_desktop::{BoardObject, Frame, Kind, Scene, Seen};
use gpui::{Context, Div, Task, Window, div, prelude::*, px, rgb};
use std::{
    cmp::Ordering,
    collections::HashMap,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Reason {
    Blocked,
    Ask,
    Marked,
    Done,
}

impl Reason {
    pub(super) fn color(self) -> u32 {
        match self {
            Self::Blocked => STALE,
            Self::Ask => 0x72d4f4,
            Self::Marked => 0xf080b4,
            Self::Done => 0x62d173,
        }
    }
}

pub(super) fn dot(reason: Reason) -> Div {
    div()
        .size(px(8.))
        .flex_none()
        .rounded_full()
        .bg(rgb(reason.color()))
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Item {
    id: String,
    pub(super) reason: Reason,
    frame: Frame,
}

impl Item {
    pub(super) fn id(&self) -> &str {
        &self.id
    }

    fn order(&self, other: &Self) -> Ordering {
        self.reason
            .cmp(&other.reason)
            .then_with(|| {
                self.frame
                    .y
                    .partial_cmp(&other.frame.y)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| {
                self.frame
                    .x
                    .partial_cmp(&other.frame.x)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| self.id.cmp(&other.id))
    }

    pub(super) fn follows(&self, last: &Self) -> bool {
        self.id != last.id && self.order(last).is_gt()
    }
}

pub(super) fn reason(scene: &Scene, object: &BoardObject) -> Option<Reason> {
    if object.archived() || scene.closed {
        return None;
    }
    if object.terminal_lifecycle() == Some("blocked") {
        Some(Reason::Blocked)
    } else if object.kind == Kind::Question && scene.asks.iter().any(|ask| ask.id == object.id) {
        Some(Reason::Ask)
    } else if scene.marker(&object.id).is_some() {
        Some(Reason::Marked)
    } else if object.terminal_needs_seen() {
        Some(Reason::Done)
    } else {
        None
    }
}

pub(super) fn items(scene: &Scene) -> Vec<Item> {
    if scene.closed {
        return Vec::new();
    }
    let mut items: Vec<_> = scene
        .on_board()
        .filter_map(|object| {
            let reason = reason(scene, object)?;
            if reason != Reason::Ask && object.drawable_frame().is_none() {
                return None;
            }
            Some(Item {
                id: object.id.clone(),
                reason,
                frame: object.frame,
            })
        })
        .collect();
    items.sort_unstable_by(Item::order);
    items
}

pub(super) enum Landing {
    Visit {
        id: String,
        origin: Box<nav_history::Origin>,
        from: BoardKey,
    },
    History(nav_history::Step),
}

type SeenVersion = (Option<u64>, Option<String>);

#[derive(Default)]
pub(super) struct Attention {
    pub(super) pending: Option<(BoardKey, Landing)>,
    pub(super) focus_terminal: Option<String>,
    pub(super) focus_ask: Option<String>,
    sent: HashMap<String, SeenVersion>,
    visible: HashMap<String, (Instant, Instant)>,
    dwell: Option<(Instant, Task<()>)>,
}

impl Attention {
    pub(super) fn reset(&mut self) {
        self.focus_terminal = None;
        self.focus_ask = None;
        self.sent.clear();
        self.visible.clear();
        self.dwell = None;
    }

    pub(super) fn install(&mut self, scene: &Scene, old: Option<&Scene>) {
        self.visible.retain(|id, _| {
            old.is_some_and(|old| {
                old.marker(id).map(|m| &m.raised_at) == scene.marker(id).map(|m| &m.raised_at)
                    && done_revision(old, id) == done_revision(scene, id)
            })
        });
        self.sent.retain(|id, (rev, stamp)| {
            *rev == done_revision(scene, id)
                && stamp.as_deref() == scene.marker(id).map(|m| m.raised_at.as_str())
        });
    }

    fn acknowledge(&mut self, scene: &Scene, id: &str, terminal: bool) -> Option<Seen> {
        let rev = terminal.then(|| done_revision(scene, id)).flatten();
        let stamp = scene.marker(id).map(|marker| marker.raised_at.as_str());
        if rev.is_none() && stamp.is_none()
            || self.sent.get(id).is_some_and(|(old_rev, old_stamp)| {
                *old_rev == rev && old_stamp.as_deref() == stamp
            })
        {
            return None;
        }
        let marker = stamp.map(str::to_owned);
        self.sent.insert(id.to_owned(), (rev, marker.clone()));
        Some(Seen {
            id: id.to_owned(),
            rev,
            marker,
        })
    }
}

impl Viewer {
    pub(super) fn next_needs_you(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.navigation_takes_text()
            || self.drag.is_some()
            || self.terminals.pointer_active()
            || self.browsers.dragging()
            || window.has_active_prompt()
            || self.attention.pending.is_some()
            || self.zoom_clamp.is_some()
        {
            return;
        }
        let Some((board, item)) = self.board_tabs.next_attention(self.selection.single()) else {
            self.edits.notice = Some("Nothing needs you".into());
            return;
        };
        let origin = nav_history::Origin {
            camera: self.camera,
            selection: self.selection.clone(),
            typing: self.terminals.typing().is_some()
                || self.browsers.typing(self.selection.single())
                || self.drawer,
        };
        if let Some(from) = self
            .board_tabs
            .active_key()
            .filter(|key| **key != board)
            .cloned()
        {
            self.land_on_tab(
                board,
                Landing::Visit {
                    id: item.id,
                    origin: Box::new(origin),
                    from,
                },
                window,
                cx,
            );
        } else {
            self.visit_needs_you(item.id, origin, None, window, cx);
        }
    }

    pub(super) fn finish_attention_landing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((board, landing)) = self.attention.pending.take() else {
            return;
        };
        if self.board_tabs.active_key() != Some(&board)
            || self.navigation_takes_text()
            || window.has_active_prompt()
        {
            return;
        }
        match landing {
            Landing::Visit { id, origin, from } => {
                self.visit_needs_you(id, *origin, Some((from, board)), window, cx)
            }
            Landing::History(step) => self.finish_navigation(step, window, cx),
        }
    }

    fn visit_needs_you(
        &mut self,
        id: String,
        origin: nav_history::Origin,
        boards: Option<(BoardKey, BoardKey)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scene) = self
            .scene
            .as_ref()
            .filter(|scene| !scene.closed && matches!(self.availability, Availability::Live))
        else {
            return;
        };
        let Some(object) = scene.object(&id) else {
            return;
        };
        let Some(reason) = reason(scene, object) else {
            return;
        };
        let item = Item {
            id,
            reason,
            frame: object.frame,
        };
        let ask = scene.asks.iter().position(|ask| ask.id == item.id);
        let size = window.viewport_size();
        let mut viewport = super::canvas(size.width.into(), size.height.into(), ask.is_some());
        viewport.h = (viewport.h - self.composer.dock_height).max(0.);
        let camera = match nav_history::present(self.camera, scene, object, viewport, true) {
            Some(camera) => camera,
            None if ask.is_some() => self.camera,
            None => return,
        };
        self.navigation.attention(origin, boards, camera, &item.id);
        self.camera = camera;
        self.selection.select(&item.id);
        self.clear_walk();
        self.edits.notice = None;
        self.link_notice = None;
        self.terminals.cancel_scroll_for_go_to(&self.browsers);
        self.leave_tile(window, cx);
        self.focus_attention_selection();
        self.acknowledge_selection(true, cx);
        self.board_tabs.visited(item);
    }

    pub(super) fn focus_attention_selection(&mut self) {
        let Some(id) = self.selection.single() else {
            return;
        };
        let Some(scene) = self
            .scene
            .as_ref()
            .filter(|scene| !scene.closed && matches!(self.availability, Availability::Live))
        else {
            return;
        };
        let Some(object) = scene.object(id) else {
            return;
        };
        if let Some(index) = scene.asks.iter().position(|ask| ask.id == id) {
            self.attention.focus_ask = Some(id.to_owned());
            self.set_drawer(true);
            self.focus_drawer(Some(index));
        } else {
            let id = id.to_owned();
            let zoom = self.camera.zoom();
            match object.kind {
                Kind::Terminal => {
                    self.terminals.focus_ready(&id, zoom);
                    if self.terminals.typing() != Some(&id) && zoom >= 0.5 {
                        self.attention.focus_terminal = Some(id);
                    }
                }
                Kind::Browser => {
                    self.browsers
                        .focus_ready(object, self.camera.screen_frame(object.frame), zoom)
                }
                _ => {}
            }
            self.set_drawer(false);
        }
    }

    pub(super) fn clear_attention(&mut self, cx: &Context<Self>) {
        if !matches!(self.availability, Availability::Live) {
            return;
        }
        let Some(scene) = self.scene.as_ref().filter(|scene| !scene.closed) else {
            return;
        };
        let entries = scene
            .attention()
            .iter()
            .map(|marker| Seen {
                id: marker.id.clone(),
                rev: None,
                marker: Some(marker.raised_at.clone()),
            })
            .collect();
        self.send_seen(entries, cx);
    }

    pub(super) fn acknowledge_selection(&mut self, terminal: bool, cx: &Context<Self>) {
        if !matches!(self.availability, Availability::Live) {
            return;
        }
        let Some(scene) = self.scene.as_ref().filter(|scene| !scene.closed) else {
            return;
        };
        let entries = if let Some(id) = self.selection.single() {
            self.attention
                .acknowledge(scene, id, terminal)
                .into_iter()
                .collect()
        } else if self.selection.len() > 1 {
            scene
                .attention()
                .iter()
                .filter(|marker| self.selection.contains(&marker.id))
                .filter_map(|marker| self.attention.acknowledge(scene, &marker.id, false))
                .collect()
        } else {
            return;
        };
        self.send_seen(entries, cx);
    }

    pub(super) fn finish_attention_focus(&mut self, window: &Window) {
        let Some(id) = self.attention.focus_terminal.as_deref() else {
            return;
        };
        if self.selection.single() != Some(id)
            || self.navigation_takes_text()
            || self.drag.is_some()
            || window.has_active_prompt()
            || !window.is_window_active()
            || !self.keyboard.is_focused(window)
            || !matches!(self.availability, Availability::Live)
        {
            self.attention.focus_terminal = None;
            return;
        }
        self.terminals.focus_ready(id, self.camera.zoom());
        if self.terminals.typing() == Some(id) {
            self.attention.focus_terminal = None;
        }
    }

    fn send_seen(&self, entries: Vec<Seen>, cx: &Context<Self>) {
        if entries.is_empty() {
            return;
        }
        let (Some(host), Some(scene)) = (self.host.clone(), &self.scene) else {
            return;
        };
        let epoch = scene.epoch;
        cx.background_executor()
            .spawn(async move {
                let _ = host.seen(epoch, entries).await;
            })
            .detach();
    }

    pub(super) fn refresh_attention_dwell(
        &mut self,
        mut viewport: Frame,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        const DWELL: Duration = Duration::from_secs(3);
        if self.board_tabs.active_attention().is_empty() && self.attention.dwell.is_none() {
            return;
        }
        let active = matches!(self.availability, Availability::Live)
            && window.is_window_active()
            && self.camera.zoom() >= 0.5
            && !window.has_active_prompt()
            && !self.dialogs().into_iter().any(|open| open);
        let items = if active {
            self.board_tabs.active_attention()
        } else {
            &[]
        };
        viewport.h = (viewport.h - self.composer.dock_height).max(0.);
        let now = Instant::now();
        let mut due = Vec::new();
        let mut earliest = None;
        for item in items {
            let Some(scene) = &self.scene else { break };
            if self.attention.sent.contains_key(&item.id)
                || !(item.reason == Reason::Done || scene.marker(&item.id).is_some())
                || !readable(self.camera.screen_frame(item.frame), viewport)
            {
                continue;
            }
            let deadline = if let Some((deadline, seen)) = self.attention.visible.get_mut(&item.id)
            {
                *seen = now;
                *deadline
            } else {
                let deadline = now + DWELL;
                self.attention
                    .visible
                    .insert(item.id.clone(), (deadline, now));
                deadline
            };
            if deadline <= now {
                due.extend(self.attention.acknowledge(scene, &item.id, true));
            } else {
                earliest =
                    Some(earliest.map_or(deadline, |earlier: Instant| earlier.min(deadline)));
            }
        }
        self.attention
            .visible
            .retain(|_, (deadline, checked)| *checked == now && *deadline > now);
        self.send_seen(due, cx);
        if self.attention.dwell.as_ref().map(|(at, _)| *at) != earliest {
            self.attention.dwell = earliest.map(|at| {
                let timer = cx
                    .background_executor()
                    .timer(at.saturating_duration_since(Instant::now()));
                let task = cx.spawn(async move |this, cx| {
                    timer.await;
                    let _ = this.update(cx, |_, cx| cx.notify());
                });
                (at, task)
            });
        }
    }
}

fn done_revision(scene: &Scene, id: &str) -> Option<u64> {
    scene
        .terminal(id)
        .filter(|o| o.terminal_needs_seen())
        .map(|o| o.rev)
}

fn readable(frame: Frame, viewport: Frame) -> bool {
    if !frame.intersects(viewport) {
        return false;
    }
    let width = (frame.x + frame.w).min(viewport.x + viewport.w) - frame.x.max(viewport.x);
    let height = (frame.y + frame.h).min(viewport.y + viewport.h) - frame.y.max(viewport.y);
    width * height >= 0.5 * (frame.w * frame.h).min(viewport.w * viewport.h)
}
