use super::{Viewer, shortcuts_config::Action};
use easl_desktop::{Link, api_call, mods::{self, Act, Ask, Generation, Mod, Press}};
use gpui::{App, AppContext, Context, Entity, Global, Task, Window};
use serde_json::Value;
use smol::channel::{self, Sender};
use std::{cell::Cell, collections::HashMap, path::PathBuf, rc::{Rc, Weak}, sync::Arc};

struct Shared(Entity<Authority>);
impl Global for Shared {}

struct Authority {
    ask: Sender<Ask>,
    shown: Arc<[Mod]>,
    active: HashMap<Arc<str>, Weak<Cell<bool>>>,
    _tasks: Vec<Task<()>>,
}

impl Authority {
    fn start(dir: PathBuf, cx: &mut App) -> Entity<Self> {
        let (ask, asks) = channel::bounded(32);
        let (show, shown) = channel::bounded(1);
        let mut tasks = vec![cx.background_executor().spawn(mods::follow(dir.clone(), Action::names(), asks, show))];
        let watcher = ask.clone();
        tasks.push(cx.background_executor().spawn(async move {
            let Some((_watch, changes)) = super::settings::watch(dir, super::settings::WatchFiles::Mods).await else { return };
            loop {
                if watcher.send(Ask::Read).await.is_err() || changes.recv().await.is_err() { return; }
            }
        }));
        cx.new(|cx: &mut Context<Self>| {
            tasks.push(cx.spawn(async move |authority, cx| {
                while let Ok(shown) = shown.recv().await {
                    if authority.update(cx, |authority, cx| {
                        authority.shown = shown;
                        cx.notify();
                    }).is_err() { return; }
                }
            }));
            Authority { ask, shown: Arc::default(), active: HashMap::new(), _tasks: tasks }
        })
    }
}

impl Viewer {
    pub(super) fn start_mods(&mut self, dir: PathBuf, cx: &mut Context<Self>) -> gpui::Subscription {
        let authority = cx.try_global::<Shared>().map(|shared| shared.0.clone()).unwrap_or_else(|| {
            let authority = Authority::start(dir.join(mods::FOLDER), cx);
            cx.set_global(Shared(authority.clone()));
            authority
        });
        cx.observe(&authority, |_, _, cx| cx.notify())
    }

    pub(super) fn shown_mods(&self, cx: &App) -> Arc<[Mod]> {
        if self.mods_subscription.is_none() || self.picture.is_some() {
            return Arc::default();
        }
        cx.try_global::<Shared>().map_or_else(Arc::default, |shared| shared.0.read(cx).shown.clone())
    }

    pub(super) fn ask_mods(&mut self, ask: Ask, cx: &mut Context<Self>) {
        let Some(authority) = cx.try_global::<Shared>().map(|shared| shared.0.clone()) else { return };
        authority.update(cx, |authority, cx| {
            let stopped = match &ask {
                Ask::Revoke { name } | Ask::Turn { name, on: false } => Some(name.clone()),
                _ => None,
            };
            if authority.ask.try_send(ask).is_err() {
                self.edits.notice = Some("Mods are busy. Try again.".into());
                cx.notify();
            } else if let Some(name) = stopped {
                if let Some(latch) = authority.active.remove(&name).and_then(|latch| latch.upgrade()) {
                    latch.set(true);
                }
            }
        });
    }

    pub(super) fn reset_mods(
        &mut self, dir: PathBuf, cx: &mut Context<Self>,
    ) -> impl Future<Output = Result<(), Arc<str>>> + use<> {
        let request = cx.try_global::<Shared>().map(|shared| shared.0.clone()).map(|authority| {
            let (reply, receipt) = channel::bounded(1);
            authority.update(cx, |authority, _| -> Result<_, &'static str> {
                authority.ask.try_send(Ask::Reset { reply }).map_err(|error| {
                    if error.is_full() { "Mods are busy. Try again." } else { "The mods service stopped. Try again." }
                })?;
                for latch in authority.active.drain().filter_map(|(_, latch)| latch.upgrade()) {
                    latch.set(true);
                }
                Ok(receipt)
            })
        });
        async move {
            match request {
                Some(Ok(receipt)) => receipt.recv().await.map_err(|_| Arc::<str>::from("The mods service stopped before confirming the reset."))?,
                Some(Err(error)) => Err(error.into()),
                None => mods::reset(dir.join(mods::FOLDER), Action::names()).await,
            }
        }
    }

    pub(super) fn press_mod(&mut self, name: &Arc<str>, generation: Generation, press: &Press, window: &mut Window, cx: &mut Context<Self>) {
        let Some(authority) = cx.try_global::<Shared>().map(|shared| shared.0.clone()) else { return };
        let name = name.clone();
        let (reply, acted) = channel::bounded(1);
        let stopped = authority.update(cx, |state, _| {
            state.ask.try_send(Ask::Activate { name: name.clone(), generation, press: press.clone(), reply }).ok()?;
            state.active.retain(|_, latch| latch.strong_count() > 0);
            if let Some(latch) = state.active.get(&name).and_then(Weak::upgrade) {
                return Some(latch);
            }
            let latch = Rc::new(Cell::new(false));
            state.active.insert(name.clone(), Rc::downgrade(&latch));
            Some(latch)
        });
        let Some(stopped) = stopped else {
            self.edits.notice = Some("Mods are busy. Try again.".into());
            return cx.notify();
        };
        let board = self.board_tabs.active_key().cloned();
        let opening = self.scene.as_ref().and_then(|scene| scene.opening.clone());
        let background = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok((version, act)) = acted.recv().await else { return };
            let action = this.update_in(cx, |viewer, window, cx| {
                if stopped.get()
                    || viewer.board_tabs.active_key() != board.as_ref()
                    || viewer.scene.as_ref().and_then(|scene| scene.opening.as_ref()) != opening.as_ref()
                    || !window.is_window_active() || viewer.dialogs().into_iter().any(|open| open)
                {
                    return None;
                }
                match act {
                    Act::Command(id) => {
                        if let Some(action) = Action::from_id(&id) {
                            viewer.menu_command(action, window, cx);
                        }
                        None
                    }
                    Act::Set(changes) => {
                        viewer.ask_mods(Ask::Change { name: name.clone(), generation, changes }, cx);
                        None
                    }
                    other => viewer.writable_scene().zip(board.as_ref()).map(|(_, board)| (board.link().clone(), board.board().to_owned(), other)),
                }
            }).ok().flatten();
            let Some((link, id, act)) = action else { return };
            let (into, result) = background.spawn(host_action(link, id, act)).await;
            let _ = this.update_in(cx, |viewer, _, cx| {
                if stopped.get()
                    || viewer.board_tabs.active_key() != board.as_ref()
                    || viewer.scene.as_ref().and_then(|scene| scene.opening.as_ref()) != opening.as_ref()
                {
                    return;
                }
                match (result, into) {
                    (Ok(value), Some(key)) => {
                        viewer.ask_mods(Ask::Complete { name, version, key, value }, cx);
                    }
                    (Err(error), _) => {
                        viewer.edits.notice = Some(error.into());
                        cx.notify();
                    }
                    _ => {}
                }
            });
        }).detach();
    }
}

async fn host_action(link: Link, board: String, act: Act) -> (Option<String>, Result<Value, String>) {
    match act {
        Act::Call { method, mut params, into } => {
            params.remove("caller");
            let result = if matches!(method.name, "layout.place" | "layout.stack" | "layout.translate" | "layout.grid") {
                // Standalone layout methods act on the host's selected board, which may not be ours.
                let request = serde_json::json!({ "board": board, "ops": [{ "method": method.name, "params": params }] });
                api_call(&link, "object.batch", request).await.map_err(|error| error.to_string())
                    .and_then(|mut reply| reply.get_mut("results").and_then(Value::as_array_mut)
                        .and_then(|rows| rows.first_mut()).map(std::mem::take)
                        .ok_or_else(|| "The host returned no layout result.".into()))
            } else {
                if method.name == "agent.prompt" {
                    for key in ["composer", "answer", "board", "staged", "viewer"] {
                        params.remove(key);
                    }
                    params.insert("from".into(), Value::from("Desktop mod"));
                } else if method.name == "view.attention" && let Some(id) = params.get("id").and_then(Value::as_str) {
                    let get = serde_json::json!({ "board": board, "id": id });
                    if let Err(error) = api_call(&link, "object.get", get).await {
                        return (into, Err(error.to_string()));
                    }
                }
                if method.takes_board {
                    params.insert("board".into(), board.into());
                }
                api_call(&link, method.name, params.into()).await.map_err(|error| error.to_string())
            };
            (into, result)
        }
        Act::Run { command, into } => {
            (into, easl_desktop::run_host_command(&link, &command).await.map(Value::from))
        }
        Act::Command(_) | Act::Set(_) => unreachable!(),
    }
}
