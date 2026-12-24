use super::{Availability, Viewer, attention::Landing, board_tabs::BoardKey};
use easl_desktop::BoardObject;
use gpui::{Context, Task, Window};
use std::{
    collections::HashMap,
    sync::{Arc, atomic::{AtomicBool, Ordering::Relaxed}},
};

#[cfg(target_os = "linux")]
#[path = "notifications_linux.rs"]
mod native;
#[cfg(target_os = "macos")]
#[path = "notifications_macos.rs"]
mod native;
#[cfg(target_os = "windows")]
#[path = "notifications_windows.rs"]
mod native;

pub(super) struct Sample {
    folder: String,
    opening: Option<String>,
    tiles: HashMap<String, Status>,
}

impl Sample {
    pub(super) fn new<'a>(root: &str, opening: Option<&str>, objects: impl IntoIterator<Item = &'a BoardObject>) -> Self {
        let tiles = objects.into_iter().filter_map(|object| {
            let blocked = match object.terminal_lifecycle()? {
                "done" => false,
                "blocked" => true,
                _ => return None,
            };
            Some((object.id.clone(), Status {
                blocked,
                seen: !blocked && !object.terminal_needs_seen(),
                name: object.terminal_notice_name().into(),
                message: object.terminal_lifecycle_message().map(Into::into),
                delivery: None,
            }))
        }).collect();
        let folder = root.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next()
            .filter(|name| !name.is_empty()).unwrap_or(root).to_owned();
        Self { folder, opening: opening.map(str::to_owned), tiles }
    }
}

struct Status {
    blocked: bool,
    seen: bool,
    name: Box<str>,
    message: Option<Box<str>>,
    delivery: Option<Arc<Delivery>>,
}

impl Status {
    fn changed(&self, previous: &Self) -> bool {
        self.blocked != previous.blocked || self.message != previous.message || self.seen != previous.seen
    }

    fn announces(&self, previous: Option<&Self>) -> bool {
        !self.seen && previous.is_none_or(|old| {
            self.blocked != old.blocked || self.blocked && self.message != old.message
        })
    }
}

struct Delivery {
    slot: u64,
    title: String,
    folder: String,
    body: Box<str>,
    current: AtomicBool,
    window_active: Arc<AtomicBool>,
}

impl Delivery {
    fn can_post(&self) -> bool {
        self.current.load(Relaxed) && !self.window_active.load(Relaxed)
    }
}

enum Command {
    Show(Arc<Delivery>),
    Close(u64),
}

struct Backend {
    commands: smol::channel::Sender<Command>,
    worker: Task<()>,
    _responses: Task<()>,
}

pub(super) struct Notifications {
    enabled: bool,
    active: Arc<AtomicBool>,
    boards: HashMap<BoardKey, Sample>,
    next_slot: u64,
    backend: Option<Backend>,
}

impl Notifications {
    pub(super) fn new(active: bool) -> Self {
        let enabled = std::env::var_os("EASL_NO_ACTIVATE").as_deref() != Some("1".as_ref());
        #[cfg(target_os = "macos")]
        let enabled = enabled && native::bundled();
        Self {
            enabled,
            active: Arc::new(AtomicBool::new(active)),
            boards: HashMap::new(),
            next_slot: 0,
            backend: None,
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(super) fn activation(&self, active: bool) {
        self.active.store(active, Relaxed);
    }

    pub(super) fn observe(&mut self, board: &BoardKey, mut sample: Sample, incremental: bool, window: &mut Window, cx: &mut Context<Viewer>) {
        self.activation(window.is_window_active());
        let mut previous = self.boards.remove(board);
        let same_opening = previous.as_ref().is_some_and(|old| old.opening == sample.opening);
        // A baseline can retire stale deliveries, but not announce changes across a gap in observation.
        let may_post = incremental && same_opening && !self.active.load(Relaxed);
        if !same_opening && let Some(old) = previous.take() {
            self.retire(old);
        }
        for (tile, status) in &mut sample.tiles {
            let old = previous.as_mut().and_then(|old| old.tiles.remove(tile));
            let announce = may_post && status.announces(old.as_ref());
            if old.as_ref().is_some_and(|old| !status.changed(old)) {
                status.delivery = old.and_then(|old| old.delivery);
                continue;
            }
            let slot = old.and_then(|old| old.delivery).map(|delivery| {
                delivery.current.store(false, Relaxed);
                delivery.slot
            });
            if announce {
                let slot = slot.unwrap_or_else(|| {
                    self.next_slot += 1;
                    self.next_slot
                });
                let (ending, default) = if status.blocked {
                    ("needs you", "Waiting for your answer.")
                } else {
                    ("is done", "Finished and waiting for your next prompt.")
                };
                let delivery = Arc::new(Delivery {
                    slot,
                    title: format!("{} {ending}", status.name),
                    folder: sample.folder.clone(),
                    body: status.message.clone().unwrap_or_else(|| default.into()),
                    current: AtomicBool::new(true),
                    window_active: self.active.clone(),
                });
                self.post(delivery.clone(), window, cx);
                status.delivery = Some(delivery);
            } else if let Some(slot) = slot {
                self.close(slot);
            }
        }
        if let Some(old) = previous {
            self.retire(old);
        }
        self.boards.insert(board.clone(), sample);
    }

    fn retire(&self, old: Sample) {
        for status in old.tiles.into_values() {
            if let Some(delivery) = status.delivery {
                delivery.current.store(false, Relaxed);
                self.close(delivery.slot);
            }
        }
    }

    pub(super) fn forget(&mut self, board: &BoardKey) {
        if let Some(old) = self.boards.remove(board) {
            self.retire(old);
        }
    }

    pub(super) fn stop(&mut self) -> Option<Task<()>> {
        self.active.store(true, Relaxed);
        self.boards.clear();
        self.backend.take().map(|backend| backend.worker)
    }

    fn open(&mut self, slot: u64) -> Option<(BoardKey, String)> {
        let (board, tile, delivery) = self.boards.iter_mut().find_map(|(board, sample)| {
            sample.tiles.iter_mut().find_map(|(tile, status)| {
                if status.delivery.as_ref()?.slot != slot {
                    return None;
                }
                Some((board.clone(), tile.clone(), status.delivery.take()?))
            })
        })?;
        delivery.current.store(false, Relaxed);
        self.close(slot);
        Some((board, tile))
    }

    fn post(&mut self, delivery: Arc<Delivery>, window: &mut Window, cx: &mut Context<Viewer>) {
        let backend = self.backend.get_or_insert_with(|| {
            let (commands, receive) = smol::channel::unbounded();
            let (respond, responses) = smol::channel::unbounded();
            let worker = cx.background_executor().spawn(native::run(receive, respond));
            let responses = cx.spawn_in(window, async move |this, cx| {
                while let Ok(slot) = responses.recv().await {
                    if this.update_in(cx, |viewer, window, cx| viewer.open_notification(slot, window, cx)).is_err() {
                        break;
                    }
                }
            });
            Backend { commands, worker, _responses: responses }
        });
        let _ = backend.commands.try_send(Command::Show(delivery));
    }

    fn close(&self, slot: u64) {
        if let Some(backend) = &self.backend {
            let _ = backend.commands.try_send(Command::Close(slot));
        }
    }
}

impl Viewer {
    pub(super) fn observe_active_notifications(&mut self, continued: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.notifications.enabled() {
            return;
        }
        let (Some(board), Some(scene)) = (self.board_tabs.active_key(), &self.scene) else { return };
        if scene.closed {
            self.notifications.forget(board);
        } else {
            let sample = Sample::new(&scene.root, scene.opening.as_deref(), scene.on_board());
            self.notifications.observe(board, sample, continued, window, cx);
        }
    }

    pub(super) fn forget_active_notifications(&mut self) {
        if let Some(board) = self.board_tabs.active_key() {
            self.notifications.forget(board);
        }
    }

    fn open_notification(&mut self, slot: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((board, tile)) = self.notifications.open(slot) else { return };
        cx.activate(true);
        window.activate_window();
        if self.board_tabs.active_key() == Some(&board) {
            if matches!(self.availability, Availability::Live)
                && let Some(scene) = &self.scene
                && let Some((item, camera)) = self.attention_destination(scene, &tile, self.camera, window)
            {
                self.visit_needs_you(item, camera, self.attention_origin(), None, window, cx);
                cx.notify();
            }
        } else {
            self.land_on_tab(board, Landing::Notification(tile), window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn terminal(lifecycle: Value) -> BoardObject {
        serde_json::from_str(&json!({
            "id": "obj_agent", "type": "terminal", "frame": {"x": 0, "y": 0, "w": 320, "h": 160},
            "z": 0, "rev": 1, "props": {"name": "Juniper", "title": "Shell", "lifecycle": lifecycle},
        }).to_string()).unwrap()
    }

    #[test]
    fn only_a_new_wait_or_finish_announces() {
        let sample = |report| Sample::new("/tmp/review", None, [&terminal(report)]);
        let first = sample(json!({"state": "blocked", "message": "Approve the first command?"}));
        let next = sample(json!({"state": "blocked", "message": "Approve the next command?", "seen": true}));
        let done = sample(json!({"state": "done", "message": "Ready to merge."}));
        let revised = sample(json!({"state": "done", "message": "Ready to review."}));
        let seen = sample(json!({"state": "done", "message": "Ready to merge.", "seen": true}));
        let id = "obj_agent";
        assert_eq!(&*first.tiles[id].name, "Juniper");
        assert_eq!(first.tiles[id].message.as_deref(), Some("Approve the first command?"));
        assert!(!first.tiles[id].announces(Some(&first.tiles[id])));
        assert!(next.tiles[id].announces(Some(&first.tiles[id])));
        assert!(done.tiles[id].announces(Some(&next.tiles[id])));
        assert!(revised.tiles[id].changed(&done.tiles[id]));
        assert!(!revised.tiles[id].announces(Some(&done.tiles[id])));
        assert!(seen.tiles[id].changed(&done.tiles[id]));
        assert!(!seen.tiles[id].announces(Some(&done.tiles[id])));
        assert!(!done.tiles[id].announces(Some(&seen.tiles[id])));
        assert!(sample(json!({"state": "working"})).tiles.is_empty());
    }

    #[test]
    fn deferred_delivery_stays_retired_after_the_focus_changes() {
        let active = Arc::new(AtomicBool::new(false));
        let delivery = Delivery {
            slot: 1, title: "Juniper needs you".into(), folder: "review".into(), body: "Continue?".into(),
            current: AtomicBool::new(true), window_active: active.clone(),
        };
        assert!(delivery.can_post());
        active.store(true, Relaxed);
        assert!(!delivery.can_post());
        delivery.current.store(false, Relaxed);
        active.store(false, Relaxed);
        assert!(!delivery.can_post());
    }
}
