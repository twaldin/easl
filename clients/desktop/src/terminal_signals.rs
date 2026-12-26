use super::Attached;
use crate::terminal::Signal;
use easl_desktop::{Host, Scene};
use gpui::{Context, Task};
use serde::Serialize;
use serde_json::{Value, json};
use smol::channel;
use std::{collections::HashMap, time::Duration};

#[derive(Serialize)]
struct Watch {
    #[serde(skip)]
    epoch: u64,
    board: String,
    opening: String,
    attached: Vec<String>,
    watched: Option<String>,
}

#[derive(Serialize)]
struct Report<'a> {
    tile: &'a str,
    kind: &'static str,
    message: Option<String>,
    answers_key: bool,
}

/// The board host elects one of the attached viewers. Focus and reports travel in order on this
/// connection, whose close gives up both the view and its right to report.
pub(super) struct Signals {
    watch: Option<Watch>,
    requests: channel::Sender<(u64, Value)>,
    _worker: Task<()>,
}

impl Signals {
    pub(super) fn new(host: Host, cx: &Context<super::Viewer>) -> Self {
        let (requests, pending) = channel::bounded(16);
        let worker = cx.background_executor().spawn(async move {
            while let Ok((epoch, params)) = pending.recv().await {
                if !host.terminal_signals(epoch, params).await { break; }
            }
        });
        Self { watch: None, requests, _worker: worker }
    }

    pub(super) fn clear(&mut self) {
        if let Some(watch) = &self.watch && self.requests.try_send((watch.epoch, json!({ "watch": null }))).is_ok() {
            self.watch = None;
        }
    }

    pub(super) fn sync(&mut self, board: &Scene, attached: &HashMap<String, Attached>, watched: Option<&str>) {
        let Some(opening) = &board.opening else { return };
        let ready = |id: &str, entry: &Attached| {
            entry.ready && board.terminal(id).is_some_and(|object| object.terminal_host.is_none())
        };
        let watched = watched.filter(|id| attached.get(*id).is_some_and(|entry| ready(id, entry)));
        if !attached.iter().any(|(id, entry)| ready(id, entry)) {
            self.clear();
            return;
        }
        let unchanged = self.watch.as_ref().is_some_and(|watch| {
            watch.epoch == board.epoch && watch.board == board.board && watch.opening == *opening && watch.watched.as_deref() == watched
                && watch.attached.len() == attached.iter().filter(|(id, entry)| ready(id, entry)).count()
                && watch.attached.iter().all(|id| attached.get(id).is_some_and(|entry| ready(id, entry)))
        });
        let watch = (!unchanged).then(|| Watch {
            epoch: board.epoch, board: board.board.clone(), opening: opening.clone(), watched: watched.map(str::to_owned),
            attached: attached.iter().filter(|(id, entry)| ready(id, entry)).map(|(id, _)| id.clone()).collect(),
        });
        let mut reports = Vec::new();
        for (id, entry) in attached {
            for (at, signal) in entry.session.take_signals() {
                if !ready(id, entry) { continue; }
                let (kind, message, answers_key) = match signal {
                    Signal::Bell(command) => ("bell", command, entry.typed.is_some_and(|key| {
                        at.checked_duration_since(key).is_some_and(|gap| gap <= Duration::from_secs(1))
                    })),
                    Signal::Notice(message) => ("notice", Some(message), false),
                    Signal::Prompt if board.terminal(id).is_some_and(|object| object.runs_agent()) => ("prompt", None, false),
                    Signal::Prompt => continue,
                    Signal::Command(message) => ("command", Some(message), false),
                };
                reports.push(Report { tile: id, kind, message, answers_key });
            }
        }
        if watch.is_none() && reports.is_empty() { return; }
        let mut params = json!({ "reports": reports });
        if let Some(watch) = &watch { params["watch"] = json!(watch); }
        if self.requests.try_send((board.epoch, params)).is_ok() && let Some(watch) = watch {
            self.watch = Some(watch);
        }
    }

    pub(super) fn submit(&self, id: &str) {
        if let Some(watch) = &self.watch {
            let _ = self.requests.try_send((watch.epoch, json!({ "reports": [{ "tile": id, "kind": "submit" }] })));
        }
    }
}
