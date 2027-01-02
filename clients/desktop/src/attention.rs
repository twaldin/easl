use super::{Availability, BODY_ZOOM, Viewer, board_tabs::BoardKey, nav_history, short_line};
use crate::palette::{ASK, DONE, MARKED, STALE, rgb};
use easl_desktop::{
    AttentionMarker, BoardObject, BoardSnapshot, Camera, Frame, Kind, Scene, Seen, WorkItem, WorkState, rfc3339,
};
use gpui::{Context, Div, Task, Window, div, prelude::*, px};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    sync::Arc,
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
            Self::Ask => ASK,
            Self::Marked => MARKED,
            Self::Done => DONE,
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
    /// How the work panel lists it.
    pub(super) row: Arc<WorkItem>,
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
    reason_if(scene, object, |id| scene.asks.iter().any(|ask| ask.id == id))
}

/// [`reason`] for many objects of `scene`.
pub(super) fn reasons(scene: &Scene) -> impl Fn(&BoardObject) -> Option<Reason> {
    let asks: HashSet<&str> = scene.asks.iter().map(|ask| ask.id.as_str()).collect();
    move |object| reason_if(scene, object, |id| asks.contains(id))
}

fn reason_if(scene: &Scene, object: &BoardObject, asks: impl Fn(&str) -> bool) -> Option<Reason> {
    if object.archived() || scene.closed {
        return None;
    }
    classify(
        object,
        object.kind == Kind::Question && asks(&object.id),
        scene.marker(&object.id).is_some(),
    )
}

fn classify(object: &BoardObject, ask: bool, marked: bool) -> Option<Reason> {
    if object.terminal_lifecycle() == Some("blocked") {
        Some(Reason::Blocked)
    } else if ask {
        Some(Reason::Ask)
    } else if marked {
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
            let asker = match reason {
                Reason::Ask => scene.asks.iter().find(|ask| ask.id == object.id)?.asker.as_deref(),
                _ => None,
            };
            item(object, reason, asker, scene.marker(&object.id))
        })
        .collect();
    items.sort_unstable_by(Item::order);
    items
}

fn item(object: &BoardObject, reason: Reason, asker: Option<&str>, marker: Option<&AttentionMarker>) -> Option<Item> {
    if reason != Reason::Ask && object.drawable_frame().is_none() {
        return None;
    }
    let (title, detail, at) = match reason {
        Reason::Ask => (object.preview().unwrap_or(object.title()), asker, object.updated),
        Reason::Marked => {
            (object.title(), marker.and_then(|marker| marker.message.as_deref()), marker.and_then(|marker| rfc3339(&marker.raised_at)))
        }
        Reason::Blocked | Reason::Done => (agent_name(object), object.terminal_lifecycle_message(), object.updated),
    };
    Some(Item {
        id: object.id.clone(),
        reason,
        frame: object.frame,
        row: Arc::new(WorkItem {
            id: object.id.clone().into(),
            title: short_line(title).into(),
            state: if reason == Reason::Done { WorkState::Done } else { WorkState::NeedsYou },
            detail: detail.map(|detail| short_line(detail).into()),
            at,
            object: Some(object.id.clone().into()),
            ..WorkItem::default()
        }),
    })
}

fn agent_name(object: &BoardObject) -> &str {
    object.agent_report.as_ref().and_then(|agent| agent.name.as_deref()).unwrap_or(object.terminal_notice_name())
}

/// The terminals of a board with an agent, as the work panel lists them. The board says when an agent
/// last reported, not since when it is in its state, which goes on from `old`.
pub(super) fn agents<'a>(objects: impl IntoIterator<Item = &'a BoardObject>, old: &[Arc<WorkItem>]) -> Arc<[Arc<WorkItem>]> {
    let rows = objects.into_iter().filter_map(|object| {
        let agent = object.agent_report.as_ref()?;
        let error = agent.error.as_deref();
        let state = match object.terminal_lifecycle() {
            Some("blocked") => WorkState::NeedsYou,
            Some("working") => WorkState::Working,
            Some("done") if object.terminal_needs_seen() => WorkState::Done,
            _ if error.is_some() => WorkState::Failed,
            _ => WorkState::Idle,
        };
        let name = agent_name(object);
        let doing = error.filter(|_| state == WorkState::Failed)
            .or(object.terminal_lifecycle_message())
            .or(object.own_title().filter(|title| *title != name))
            .unwrap_or(&agent.kind);
        let at = old.iter().find(|row| row.id == object.id.as_str() && row.state == state).map_or(object.updated, |row| row.at);
        Some(Arc::new(WorkItem {
            id: object.id.clone().into(),
            title: short_line(name).into(),
            state,
            detail: Some(short_line(doing).into()),
            project: object.terminal_folder().filter(|folder| *folder != name).map(|folder| folder.to_owned().into()),
            at,
            object: Some(object.id.clone().into()),
            ..WorkItem::default()
        }))
    });
    rows.collect()
}

pub(super) fn snapshot_items(snapshot: BoardSnapshot) -> Vec<Item> {
    if snapshot.closed {
        return Vec::new();
    }
    let marked: HashMap<_, _> = snapshot.attention.iter().map(|marker| (marker.id.as_str(), marker)).collect();
    // Arrow routing can change a marked arrow's frame and its place in reading order.
    if !marked.is_empty() && snapshot.objects.iter().any(|o| o.kind == Kind::Arrow && marked.contains_key(o.id.as_str())) {
        return items(&Scene::from_snapshot(snapshot));
    }
    let mut items: Vec<_> = snapshot.objects.iter().filter(|object| !object.archived())
        .filter_map(|object| {
            let marker = marked.get(object.id.as_str()).copied();
            item(object, classify(object, object.open_ask(), marker.is_some())?, object.asker(), marker)
        })
        .collect();
    items.sort_unstable_by(Item::order);
    items
}

pub(super) enum Landing {
    Visit(String),
    /// Any tile, whether or not it needs the user.
    Tile(String),
    Notification(String),
    History(nav_history::Step),
}

struct Sent {
    attempt: u64,
    rev: Option<u64>,
    marker: Option<String>,
}

#[derive(Default)]
pub(super) struct Attention {
    pub(super) focus_tile: Option<String>,
    pub(super) focus_ask: Option<String>,
    sent: HashMap<String, Sent>,
    next_attempt: u64,
    visible: HashMap<String, (Option<Instant>, Instant)>,
    dwell: Option<(Instant, Task<()>)>,
}

impl Attention {
    pub(super) fn reset(&mut self) {
        self.focus_tile = None;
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
        self.sent.retain(|id, seen| {
            (seen.rev.is_none() || seen.rev == done_revision(scene, id))
                && seen.marker.as_deref() == scene.marker(id).map(|m| m.raised_at.as_str())
        });
    }

    fn acknowledge(&mut self, scene: &Scene, id: &str, terminal: bool) -> Option<Seen> {
        let rev = terminal.then(|| done_revision(scene, id)).flatten();
        let stamp = scene.marker(id).map(|marker| marker.raised_at.as_str());
        if rev.is_none() && stamp.is_none()
            || self.sent.get(id).is_some_and(|seen| {
                seen.rev == rev && seen.marker.as_deref() == stamp
            })
        {
            return None;
        }
        self.next_attempt += 1;
        let attempt = self.next_attempt;
        let marker = stamp.map(str::to_owned);
        self.sent.insert(id.to_owned(), Sent { attempt, rev, marker: marker.clone() });
        Some(Seen { attempt, id: id.to_owned(), rev, marker })
    }

    fn refused(&mut self, entry: Seen) {
        if self.sent.get(&entry.id).is_some_and(|sent| sent.attempt == entry.attempt) {
            self.sent.remove(&entry.id);
            // An explicit revisit may retry. A continuously visible refusal may not keep arming dwell.
            self.visible.insert(entry.id, (None, Instant::now()));
        }
    }
}

impl Viewer {
    pub(super) fn next_needs_you(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_land_attention() || self.board_tabs.landing.is_some() {
            return;
        }
        let Some((board, item)) = self.board_tabs.next_attention(self.selection.single()) else {
            self.edits.notice = Some("Nothing needs you".into());
            return;
        };
        if self.board_tabs.active_key().is_some_and(|key| *key != board) {
            self.land_on_tab(board, Landing::Visit(item.id), window, cx);
        } else {
            let Some(scene) = &self.scene else { return };
            let Some((item, camera)) = self.attention_destination(scene, &item.id, self.camera, window) else {
                return;
            };
            self.visit_needs_you(item, camera, self.attention_origin(), None, window, cx);
        }
    }

    pub(super) fn can_land_attention(&self) -> bool {
        matches!(self.availability, Availability::Live)
            && !self.navigation_takes_text()
            && self.drag.is_none()
            && !self.terminals.pointer_active()
            && !self.browsers.dragging()
            && self.zoom_clamp.is_none()
    }

    pub(super) fn attention_origin(&self) -> nav_history::Origin {
        nav_history::Origin { camera: self.camera, selection: self.selection.clone(), focus: self.attention_focus() }
    }

    fn attention_focus(&self) -> nav_history::Focus {
        let selection = self.selection.single();
        if self.drawer {
            nav_history::Focus::Drawer {
                cursor: self.drawer_cursor.clone(),
                toured_ask: self.attention.focus_ask.clone(),
            }
        } else if self.terminals.typing().is_some() || self.browsers.typing(selection)
            || self.attention.focus_tile.as_deref().is_some_and(|id| selection == Some(id))
        {
            nav_history::Focus::Typing
        } else {
            nav_history::Focus::Canvas
        }
    }

    pub(super) fn attention_destination(
        &self, scene: &Scene, id: &str, camera: Camera, window: &Window,
    ) -> Option<(Item, Camera)> {
        let object = scene.object(id)?;
        let reason = reason(scene, object)?;
        let item = item(object, reason, None, None)?;
        let ask = scene.asks.iter().position(|ask| ask.id == item.id);
        let mut viewport = self.canvas_for(window, self.work.open || ask.is_some());
        viewport.h = (viewport.h - self.composer_dock_height_on(Some(scene))).max(0.);
        let camera = match nav_history::present(camera, scene, object, viewport, true) {
            Some(camera) => camera,
            None if ask.is_some() => camera,
            None => return None,
        };
        Some((item, camera))
    }

    pub(super) fn visit_needs_you(
        &mut self, item: Item, camera: Camera, origin: nav_history::Origin,
        boards: Option<(BoardKey, BoardKey)>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        self.visit_tile(&item.id, camera, origin, boards, window, cx);
        self.board_tabs.visited(item);
    }

    pub(super) fn visit_tile(
        &mut self, id: &str, camera: Camera, origin: nav_history::Origin,
        boards: Option<(BoardKey, BoardKey)>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        self.camera = camera;
        self.selection.select(id);
        self.reconcile_group_selection();
        self.reveal_selected();
        self.clear_walk();
        self.edits.notice = None;
        self.link_notice = None;
        self.terminals.cancel_scroll_for_go_to(&self.browsers);
        self.leave_tile(window, cx);
        self.focus_attention_selection();
        self.navigation.attention(origin, boards, camera, id, self.attention_focus());
        self.finish_attention_focus(window);
        self.acknowledge_selection(true, cx);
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
            let focusable = matches!(object.kind, Kind::Terminal | Kind::Browser) && zoom >= BODY_ZOOM;
            self.set_drawer(false);
            if focusable {
                self.attention.focus_tile = Some(id);
            }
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
                attempt: 0,
                id: marker.id.clone(),
                rev: None,
                marker: Some(marker.raised_at.clone()),
            })
            .collect();
        self.send_seen(entries, false, cx);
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
        self.send_seen(entries, true, cx);
    }

    pub(super) fn finish_attention_focus(&mut self, window: &Window) {
        let Some(id) = self.attention.focus_tile.as_deref() else {
            return;
        };
        if self.selection.single() != Some(id)
            || self.drawer
            || self.navigation_takes_text()
            || self.drag.is_some()
            || !window.is_window_active()
            || !self.keyboard.is_focused(window)
            || !matches!(self.availability, Availability::Live)
        {
            self.attention.focus_tile = None;
            return;
        }
        let zoom = self.camera.zoom();
        let ready = match self.scene.as_ref().and_then(|scene| scene.object(id)) {
            Some(object) if object.kind == Kind::Terminal && zoom >= BODY_ZOOM => {
                self.terminals.focus_ready(id, zoom);
                self.terminals.typing() == Some(id)
            }
            Some(object) if object.kind == Kind::Browser && zoom >= BODY_ZOOM => {
                self.browsers.focus_ready(object, self.camera.screen_frame(object.frame), zoom);
                self.browsers.typing(Some(id))
            }
            _ => true,
        };
        if ready {
            self.attention.focus_tile = None;
        }
    }

    fn send_seen(&self, entries: Vec<Seen>, track: bool, cx: &Context<Self>) {
        if entries.is_empty() {
            return;
        }
        let (Some(host), Some(scene)) = (self.host.clone(), &self.scene) else {
            return;
        };
        let scope = (self.link, scene.epoch);
        cx.spawn(async move |this, cx| {
            let report = host.seen(scope.1, entries).await;
            if !report.refused.is_empty() {
                let _ = this.update(cx, |viewer, cx| {
                    if !viewer.current_seen_scope(scope) {
                        return;
                    }
                    if report.unsupported || !track {
                        viewer.edits.notice = Some(if report.unsupported {
                            "This host cannot safely acknowledge attention markers. Update easld to clear them.".into()
                        } else {
                            format!("Host did not clear {} attention marker(s)", report.refused.len()).into()
                        });
                        cx.notify();
                    }
                    if track {
                        viewer.seen_refused(scope, report.refused);
                    }
                });
            }
        }).detach();
    }

    fn current_seen_scope(&self, scope: (u64, u64)) -> bool {
        self.link == scope.0 && self.scene.as_ref().is_some_and(|scene| scene.epoch == scope.1)
    }

    fn seen_refused(&mut self, scope: (u64, u64), entries: Vec<Seen>) {
        if self.current_seen_scope(scope) {
            for entry in entries {
                self.attention.refused(entry);
            }
        }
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
            && self.camera.zoom() >= BODY_ZOOM
            && !self.dialogs().into_iter().any(|open| open);
        let items = if active {
            self.board_tabs.active_attention()
        } else {
            &[]
        };
        viewport.h = (viewport.h - self.composer_dock_height()).max(0.);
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
                    .insert(item.id.clone(), (Some(deadline), now));
                Some(deadline)
            };
            let Some(deadline) = deadline else { continue };
            if deadline <= now {
                due.extend(self.attention.acknowledge(scene, &item.id, true));
            } else {
                earliest =
                    Some(earliest.map_or(deadline, |earlier: Instant| earlier.min(deadline)));
            }
        }
        self.attention
            .visible
            .retain(|_, (deadline, checked)| *checked == now && deadline.is_none_or(|deadline| deadline > now));
        self.send_seen(due, true, cx);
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn delayed_refusal_cannot_release_a_new_attempt_with_identical_guards() {
        let scene = Scene::from_snapshot(serde_json::from_str(&json!({
            "board": "brd_seen", "root": "/fixture", "revision": 1,
            "objects": [{"id": "obj_done", "type": "terminal", "rev": 1, "z": 0,
                "frame": {"x": 0, "y": 0, "w": 100, "h": 100},
                "props": {"lifecycle": {"state": "done"}}}],
            "attention": [{"id": "obj_done", "raisedAt": "first"}]
        }).to_string()).unwrap());
        let mut attention = Attention::default();
        let header = attention.acknowledge(&scene, "obj_done", false).unwrap();
        let body = attention.acknowledge(&scene, "obj_done", true).unwrap();
        assert_eq!(body.rev, Some(1));
        let latest = attention.acknowledge(&scene, "obj_done", false).unwrap();
        assert_eq!((&header.rev, &header.marker), (&latest.rev, &latest.marker));
        attention.refused(header);
        attention.refused(body);
        assert!(attention.acknowledge(&scene, "obj_done", false).is_none());
        attention.refused(latest);
        assert!(matches!(attention.visible.get("obj_done"), Some((None, _))));
        assert!(attention.acknowledge(&scene, "obj_done", false).is_some());
    }

    #[test]
    fn refusal_allows_an_explicit_revisit_without_rearming_dwell_or_forgetting_a_new_mark() {
        gpui_platform::headless().run(|cx| {
            let window = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                super::super::open(crate::Launch {
                    source: crate::Source::Reply(Default::default()),
                    board: Some("brd_seen".into()),
                    no_recent: true,
                }, window, cx)
            }).unwrap();
            window.update(cx, |viewer, _, _| {
                let scene = |stamp| Scene::from_snapshot(serde_json::from_str(&json!({
                    "board":"brd_seen", "root":"/fixture", "revision":1,
                    "objects":[{"id":"obj_note","type":"note","rev":1,"z":0,
                        "frame":{"x":0,"y":0,"w":100,"h":100},"props":{}}],
                    "attention":[{"id":"obj_note","raisedAt":stamp}]
                }).to_string()).unwrap());
                viewer.scene = Some(scene("first"));
                viewer.selection.select("obj_note");
                let id = viewer.selection.single().unwrap();
                let old = viewer.scene.as_ref().unwrap();
                let scope = (viewer.link, old.epoch);
                let attempt = viewer.attention.acknowledge(old, id, false).unwrap();
                assert!(viewer.attention.acknowledge(old, id, false).is_none());
                viewer.seen_refused(scope, vec![attempt]);
                let unchanged = scene("first");
                viewer.attention.install(&unchanged, viewer.scene.as_ref());
                viewer.scene = Some(unchanged);
                assert!(matches!(viewer.attention.visible.get("obj_note"), Some((None, _))));
                let retry = viewer.attention.acknowledge(viewer.scene.as_ref().unwrap(), "obj_note", false).unwrap();
                assert_eq!(retry.marker.as_deref(), Some("first"));
                let newer = scene("newer");
                viewer.attention.install(&newer, viewer.scene.as_ref());
                viewer.scene = Some(newer);
                let next = viewer.attention.acknowledge(viewer.scene.as_ref().unwrap(), "obj_note", false).unwrap();
                assert_eq!(next.marker.as_deref(), Some("newer"));
                viewer.seen_refused(scope, vec![retry]);
                assert!(viewer.attention.acknowledge(viewer.scene.as_ref().unwrap(), "obj_note", false).is_none());
            }).unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }
}
