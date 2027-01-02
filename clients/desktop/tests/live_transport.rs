#![cfg(unix)]

use easl_desktop::{
    Answer, Answered, Answers, BoardTarget, BoardUpdate, ClosedBoard, Closing, CodeLocation, Follower, Host, HostBoards, Link,
    NoteText, OpenBoard, Opened, QuestionStep, Scene, Seen, TransportError, Worktree, answer_channel, follow_board,
};
use serde_json::{Value, json};
use smol::{
    Task, Timer,
    channel::Receiver,
    future,
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::unix::{UnixListener, UnixStream},
};
use std::{
    fs,
    future::Future,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

const BOARD: &str = "brd_live";
const OTHER: &str = "brd_other";
const GET_ID: &str = "easl-viewer-board";
const ANSWER_ID: &str = "easl-viewer-answer";
const NOTE_ID: &str = "easl-viewer-note";

struct SocketDir(PathBuf);

impl SocketDir {
    fn private() -> Self {
        Self::under(&std::env::temp_dir())
    }

    fn under(root: &Path) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = root.join(format!(
            "easl-live-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for SocketDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Peer(BufReader<UnixStream>);

impl Peer {
    async fn read(&mut self) -> Value {
        let mut line = String::new();
        self.0.read_line(&mut line).await.unwrap();
        assert!(line.ends_with('\n'), "missing request: {line:?}");
        serde_json::from_str(&line).unwrap()
    }

    async fn send(&mut self, message: Value) {
        let mut line = serde_json::to_vec(&message).unwrap();
        line.push(b'\n');
        self.0.get_mut().write_all(&line).await.unwrap();
    }

    async fn expect_subscribe(&mut self) -> Value {
        self.expect_subscription(json!(BOARD)).await
    }

    /// An `events.subscribe` to the events a link follows, of the board `board` names; null, as a
    /// [`Follower`] link subscribes, of every board.
    async fn expect_subscription(&mut self, board: Value) -> Value {
        let request = self.read().await;
        assert_eq!(request["method"], "events.subscribe");
        assert_eq!(request["params"]["board"], board);
        let mut events: Vec<_> = request["params"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event.as_str().unwrap())
            .collect();
        events.sort_unstable();
        assert_eq!(
            events,
            [
                "attention.changed",
                "board.closed",
                "board.opened",
                #[cfg(feature = "viewer")]
                "client.changed",
                "composer.returned",
                "composer.submitted",
                "object.created",
                "object.deleted",
                "object.updated",
            ],
        );
        assert!(request["id"].is_string());
        request["id"].clone()
    }

    async fn subscribe(&mut self) {
        let id = self.expect_subscribe().await;
        self.ack(id).await;
    }

    /// A [`Follower`] link's one subscription, to every board's events.
    async fn subscribe_host(&mut self) {
        let id = self.expect_subscription(Value::Null).await;
        self.ack(id).await;
    }

    async fn expect_list(&mut self) -> Value {
        let request = self.read().await;
        assert_eq!(request["method"], "board.list");
        assert_eq!(request["params"], json!({}));
        request["id"].clone()
    }

    async fn list(&mut self, boards: Value) {
        let id = self.expect_list().await;
        self.send(json!({"id": id, "ok": true, "result": {"boards": boards}}))
            .await;
    }

    async fn ack(&mut self, id: Value) {
        self.send(json!({"id": id, "ok": true, "result": {}})).await;
    }

    async fn expect_lifecycle(&mut self, method: &str, params: Value) -> Value {
        let request = self.read().await;
        assert_eq!(request["method"], method);
        assert_eq!(request["params"], params);
        request["id"].clone()
    }

    async fn expect_get(&mut self) {
        self.expect_get_of(BOARD).await;
    }

    async fn expect_get_of(&mut self, board: &str) {
        let request = self.read().await;
        assert_eq!(request["id"], GET_ID);
        assert_eq!(request["method"], "board.get");
        assert_eq!(request["params"], json!({"board": board}));
    }

    async fn event(&mut self, event: &str, board: &str) {
        self.send(json!({"event": event, "board": board, "data": [{"opaque": true}]}))
            .await;
    }

    async fn snapshot(&mut self, board: &str, revision: u64, closed: bool) {
        self.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": board, "root": "/fixture", "revision": revision, "closed": closed, "objects": []
        }}))
        .await;
    }

    async fn reject_get(&mut self, code: &str) {
        self.send(json!({"id": GET_ID, "ok": false, "error": {
            "code": code, "message": "unavailable for now"
        }}))
        .await;
    }

    /// The one `object.update` that writes an answer, as the host receives it.
    async fn expect_answer(&mut self) -> Value {
        let request = self.read().await;
        assert_eq!(request["id"], ANSWER_ID);
        assert_eq!(request["method"], "object.update");
        request
    }

    async fn answered(&mut self, id: &str, rev: u64) {
        self.send(json!({"id": ANSWER_ID, "ok": true, "result": {"object": {
            "id": id, "type": "question", "rev": rev, "props": {"status": "answered"}
        }}}))
        .await;
    }

    async fn refuse_answer(&mut self, code: &str, message: &str) {
        self.send(json!({"id": ANSWER_ID, "ok": false, "error": {
            "code": code, "message": message
        }}))
        .await;
    }

    /// The `object.get` that reads note `id` whole, as the host receives it: of `board` alone, if
    /// it names one.
    async fn expect_note_read(&mut self, id: &str, board: Option<&str>) {
        let mut params = json!({"id": id});
        if let Some(board) = board {
            params["board"] = json!(board);
        }
        assert_eq!(
            self.read().await,
            json!({"id": NOTE_ID, "method": "object.get", "params": params})
        );
    }

    async fn note(&mut self, id: &str, rev: u64, markdown: &str) {
        self.send(json!({"id": NOTE_ID, "ok": true, "result": {"object": {
            "id": id, "type": "note", "rev": rev, "props": {"markdown": markdown}
        }}}))
        .await;
    }

    async fn expect_quiet(&mut self) {
        future::or(
            async {
                let bytes = self.0.fill_buf().await.unwrap();
                panic!("unexpected request or disconnect: {bytes:?}");
            },
            async {
                Timer::after(Duration::from_millis(450)).await;
            },
        )
        .await;
    }
}

fn with_peer<F>(
    scenario: impl FnOnce(Peer, Receiver<BoardUpdate>, Task<Result<(), TransportError>>) -> F,
) where
    F: Future<Output = ()>,
{
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (peer, rx, worker) = follow(&listener, &path).await;
        scenario(peer, rx, worker).await;
    });
}

fn listen() -> (SocketDir, PathBuf, UnixListener) {
    let dir = SocketDir::private();
    let path = dir.0.join("peer.sock");
    let listener = UnixListener::bind(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    (dir, path, listener)
}

async fn follow(
    listener: &UnixListener,
    path: &Path,
) -> (
    Peer,
    Receiver<BoardUpdate>,
    Task<Result<(), TransportError>>,
) {
    let (peer, updates, _answers, worker) = follow_answering(listener, path).await;
    (peer, updates, worker)
}

/// A link that can answer. [`follow`] drops its answers, as a viewer with nothing to answer would.
async fn follow_answering(
    listener: &UnixListener,
    path: &Path,
) -> (
    Peer,
    Receiver<BoardUpdate>,
    Answers,
    Task<Result<(), TransportError>>,
) {
    let (tx, rx) = smol::channel::bounded(4);
    let (answers, requests) = answer_channel();
    let link = Link::Socket(path.to_owned());
    let worker = smol::spawn(async move { follow_board(&link, BOARD, tx, requests).await });
    let (stream, _) = listener.accept().await.unwrap();
    (Peer(BufReader::new(stream)), rx, answers, worker)
}

/// Fails a scenario that hangs. Some start a real `easld` and git, which a busy machine slows.
fn within_deadline(scenario: impl Future<Output = ()>) {
    smol::block_on(future::or(
        async {
            Timer::after(Duration::from_secs(30)).await;
            panic!("live transport did not complete the scripted exchange");
        },
        scenario,
    ));
}

async fn next_scene(updates: &Receiver<BoardUpdate>) -> Scene {
    match updates.recv().await.unwrap() {
        BoardUpdate::Sample(scene) => scene,
        other => panic!("expected a sample, got {other:?}"),
    }
}

async fn expect_unavailable(updates: &Receiver<BoardUpdate>, expected: &str) {
    assert!(matches!(
        updates.recv().await.unwrap(),
        BoardUpdate::Unavailable(TransportError::Server { code, .. }) if code == expected
    ));
}

#[test]
fn refreshes_once_for_changes_before_the_initial_snapshot_reply() {
    with_peer(|mut peer, updates, worker| async move {
        let id = peer.expect_subscribe().await;
        peer.event("object.created", BOARD).await;
        peer.expect_quiet().await;
        peer.ack(id).await;
        peer.expect_get().await;
        for _ in 0..32 {
            peer.event("object.created", BOARD).await;
            peer.event("object.updated", BOARD).await;
            peer.event("object.deleted", BOARD).await;
        }
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": 30,
            "terminalHome": "/daemon/home", "objects": []
        }})).await;
        let scene = next_scene(&updates).await;
        assert_eq!(scene.revision, 30);
        assert_eq!(scene.terminal_home.as_deref(), Some("/daemon/home"));
        peer.expect_get().await;
        peer.event("board.closed", "brd_elsewhere").await;
        peer.event("object.updated", "brd_elsewhere").await;
        peer.event("object.some_future_event", BOARD).await;
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": 31,
            "terminalHome": "/daemon/home", "objects": []
        }})).await;
        let scene = next_scene(&updates).await;
        assert_eq!(scene.revision, 31);
        assert_eq!(scene.terminal_home.as_deref(), Some("/daemon/home"));
        peer.expect_quiet().await;
        drop(updates);
        worker.await.unwrap();
    });
}

/// A new link would wait for the same host, and longer.
#[test]
fn a_host_that_stands_still_keeps_its_link_and_the_viewer_hears_that_it_waits() {
    with_peer(|mut peer, updates, worker| async move {
        peer.subscribe().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 1, false).await;
        next_scene(&updates).await;
        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Late(true)));
        Timer::after(Duration::from_secs(3)).await;
        peer.snapshot(BOARD, 2, false).await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Late(false)));
        assert_eq!(next_scene(&updates).await.revision, 2);
        drop(updates);
        worker.await.unwrap();
    });
}

/// A host that answers `boardCursor` lists what changed since the link's last read, and the scene
/// still holds the whole board. A whole listing replaces what the link holds.
#[test]
fn a_host_that_takes_cursors_sends_only_what_changed() {
    fn note(id: &str, z: u64, rev: u64) -> Value {
        json!({"id": id, "type": "note", "z": z, "rev": rev, "props": {"markdown": id},
            "frame": {"x": 0, "y": 0, "w": 10, "h": 10}})
    }
    async fn reply(peer: &mut Peer, holds: &str, revision: u64, next: &str, changes: Value) {
        let request = peer.read().await;
        assert_eq!(request["method"], "board.get");
        assert_eq!(request["params"], json!({"board": BOARD, "cursor": holds}));
        let mut result = json!({"board": BOARD, "root": "/fixture", "revision": revision, "cursor": next});
        result.as_object_mut().unwrap().append(&mut changes.as_object().unwrap().clone());
        peer.send(json!({"id": GET_ID, "ok": true, "result": result})).await;
    }
    async fn shown(updates: &Receiver<BoardUpdate>) -> Vec<(String, u64)> {
        let scene = next_scene(updates).await;
        scene.objects.iter().map(|object| (object.id.clone(), object.rev)).collect()
    }
    let holds = |objects: &[(&str, u64)]| -> Vec<(String, u64)> {
        objects.iter().map(|(id, rev)| (id.to_string(), *rev)).collect()
    };

    with_peer(|mut peer, updates, worker| async move {
        let id = peer.expect_subscribe().await;
        peer.send(json!({"id": id, "ok": true, "result": {"boardCursor": true}})).await;
        let objects = [note("obj_a", 1, 1), note("obj_b", 2, 1), note("obj_c", 3, 1)];
        reply(&mut peer, "", 1, "one", json!({"objects": objects})).await;
        assert_eq!(shown(&updates).await, holds(&[("obj_a", 1), ("obj_b", 1), ("obj_c", 1)]));

        // One edited and moved to the front, one deleted, one made behind the rest.
        peer.event("object.updated", BOARD).await;
        let objects = [note("obj_a", 9, 2), note("obj_d", 0, 1)];
        reply(&mut peer, "one", 2, "two", json!({"objects": objects, "removed": ["obj_b"]})).await;
        assert_eq!(shown(&updates).await, holds(&[("obj_d", 1), ("obj_c", 1), ("obj_a", 2)]));

        // The host no longer knows the cursor.
        peer.event("object.updated", BOARD).await;
        reply(&mut peer, "two", 3, "three", json!({"objects": [note("obj_c", 3, 2)]})).await;
        assert_eq!(shown(&updates).await, holds(&[("obj_c", 2)]));

        peer.event("object.deleted", BOARD).await;
        reply(&mut peer, "three", 4, "four", json!({"objects": [], "removed": ["obj_c"]})).await;
        assert_eq!(shown(&updates).await, holds(&[]));
        drop(updates);
        worker.await.unwrap();
    });
}

/// A host that answers `boardRoutes` lists the lines of `avoid` arrows, which the scene draws as they
/// are, and keeps while the host does not list the arrow again. One listed without a line is routed here.
#[test]
fn a_host_that_lists_lines_has_them_drawn_as_they_are() {
    async fn drawn(peer: &mut Peer, updates: &Receiver<BoardUpdate>, revision: u64, changes: Value) -> Vec<[f64; 2]> {
        assert_eq!(peer.read().await["params"]["routes"], true);
        let mut result = json!({"board": BOARD, "root": "/fixture", "revision": revision, "cursor": "next"});
        result.as_object_mut().unwrap().append(&mut changes.as_object().unwrap().clone());
        peer.send(json!({"id": GET_ID, "ok": true, "result": result})).await;
        let scene = next_scene(updates).await;
        scene.object("obj_v").unwrap().arrow().unwrap().path().to_vec()
    }
    let tile = |id: &str, x: u64| json!({"id": id, "type": "note", "z": 1, "rev": 1, "props": {"markdown": id},
        "frame": {"x": x, "y": 0, "w": 100, "h": 100}});
    let arrow = |rev: u64| json!({"id": "obj_v", "type": "arrow", "z": 2, "rev": rev, "frame": {"x": 106, "y": 50, "w": 188, "h": 90},
        "props": {"from": {"object": "obj_a"}, "to": {"object": "obj_b"}, "route": "avoid"}});
    // Not a line that the search here would find.
    let line = [[106., 50.], [130.1, 50.], [130.1, 140.], [270., 140.], [270., 50.], [294., 50.]];

    with_peer(|mut peer, updates, worker| async move {
        let id = peer.expect_subscribe().await;
        peer.send(json!({"id": id, "ok": true, "result": {"boardCursor": true, "boardRoutes": true}})).await;
        let objects = [tile("obj_a", 0), tile("obj_b", 300), arrow(1)];
        let listed = json!({"objects": objects, "routes": {"obj_v": line}});
        assert_eq!(drawn(&mut peer, &updates, 1, listed).await, line);

        peer.event("object.updated", BOARD).await;
        let other = json!({"objects": [tile("obj_c", 900)], "removed": [], "routes": {}});
        assert_eq!(drawn(&mut peer, &updates, 2, other).await, line);

        peer.event("object.updated", BOARD).await;
        let lost = json!({"objects": [arrow(2)], "removed": []});
        let path = drawn(&mut peer, &updates, 3, lost).await;
        assert!(path.len() > 1 && path != line, "{path:?}");
        drop(updates);
        worker.await.unwrap();
    });
}

const FIRST_RAISE: &str = "2026-10-17T00:00:00.000000001Z";
const SECOND_RAISE: &str = "2026-10-17T00:00:00.000000002Z";

async fn attention_snapshot(peer: &mut Peer, stamp: Option<&str>) {
    let mut result = json!({
        "board": BOARD, "root": "/fixture", "revision": 5, "opening": "attention",
        "objects": [{"id": "obj_marked", "type": "note", "rev": 7, "z": 1,
                     "frame": {"x": 0, "y": 0, "w": 460, "h": 244},
                     "props": {"markdown": "Read me"}}]
    });
    if let Some(stamp) = stamp {
        result["attention"] = json!([
            {"id": "obj_marked", "raisedAt": stamp, "message": "Read this", "raisedBy": "obj_agent"},
            {"id": "obj_bad_marker", "raisedAt": 0}
        ]);
    }
    peer.send(json!({"id": GET_ID, "ok": true, "result": result}))
        .await;
}

#[test]
fn attention_events_refresh_an_in_flight_snapshot_at_the_same_revision() {
    with_peer(|mut peer, updates, worker| async move {
        peer.subscribe().await;
        peer.expect_get().await;
        peer.event("attention.changed", BOARD).await;
        attention_snapshot(&mut peer, None).await;
        assert!(next_scene(&updates).await.attention().is_empty());

        peer.expect_get().await;
        attention_snapshot(&mut peer, Some(FIRST_RAISE)).await;
        let scene = next_scene(&updates).await;
        let marker = scene.marker("obj_marked").unwrap();
        assert_eq!(marker.raised_at, FIRST_RAISE);
        assert_eq!(marker.message.as_deref(), Some("Read this"));
        assert_eq!(marker.raised_by.as_deref(), Some("obj_agent"));
        assert!(scene.marker("obj_bad_marker").is_none());

        peer.event("attention.changed", BOARD).await;
        peer.expect_get().await;
        attention_snapshot(&mut peer, None).await;
        assert!(next_scene(&updates).await.attention().is_empty());
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn coalesces_a_burst_and_keeps_a_fragment_across_the_refresh_deadline() {
    with_peer(|mut peer, updates, worker| async move {
        peer.subscribe().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 1, false).await;
        assert_eq!(next_scene(&updates).await.revision, 1);

        let mut bytes =
            b"{\"event\":\"object.updated\",\"board\":\"brd_live\",\"data\":{}}\n".repeat(32);
        bytes.extend_from_slice(b"{\"event\":\"object.future");
        peer.0.get_mut().write_all(&bytes).await.unwrap();
        peer.expect_get().await;
        peer.0
            .get_mut()
            .write_all(b"\",\"board\":\"brd_live\",\"data\":{}}\n")
            .await
            .unwrap();
        peer.snapshot(BOARD, 33, false).await;
        assert_eq!(next_scene(&updates).await.revision, 33);
        peer.expect_quiet().await;
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn rests_after_a_slow_read_before_reading_again() {
    with_peer(|mut peer, updates, worker| async move {
        peer.subscribe().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 1, false).await;
        assert_eq!(next_scene(&updates).await.revision, 1);

        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        Timer::after(Duration::from_millis(150)).await;
        peer.event("object.updated", BOARD).await;
        let replied = Instant::now();
        peer.snapshot(BOARD, 2, false).await;
        assert_eq!(next_scene(&updates).await.revision, 2);
        peer.expect_get().await;
        // A read that took at least 150 ms is not repeated for three times as long after its reply.
        let rested = replied.elapsed();
        assert!(
            rested >= Duration::from_millis(450),
            "read again after {rested:?}"
        );
        peer.snapshot(BOARD, 3, false).await;
        assert_eq!(next_scene(&updates).await.revision, 3);
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn lifecycle_supersedes_an_in_flight_reply_and_reopen_accepts_a_lower_revision() {
    with_peer(|mut peer, updates, worker| async move {
        peer.subscribe().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 50, false).await;
        assert_eq!(next_scene(&updates).await.revision, 50);
        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 49, false).await;
        peer.event("object.deleted", BOARD).await;
        peer.expect_get().await;
        peer.event("board.closed", BOARD).await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        peer.event("board.opened", BOARD).await;
        peer.snapshot(BOARD, 51, false).await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 2, false).await;
        assert_eq!(next_scene(&updates).await.revision, 2);
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn missing_board_ignores_edits_until_reopen() {
    with_peer(|mut peer, updates, worker| async move {
        peer.subscribe().await;
        peer.expect_get().await;
        peer.reject_get("not_found").await;
        expect_unavailable(&updates, "not_found").await;
        peer.event("object.created", BOARD).await;
        peer.expect_quiet().await;
        peer.event("board.opened", BOARD).await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 3, false).await;
        assert_eq!(next_scene(&updates).await.revision, 3);
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn failed_close_needs_no_open_event_and_does_not_poll() {
    with_peer(|mut peer, updates, worker| async move {
        peer.subscribe().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 50, false).await;
        assert_eq!(next_scene(&updates).await.revision, 50);

        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        peer.reject_get("conflict").await;
        expect_unavailable(&updates, "conflict").await;
        peer.expect_get().await;
        peer.reject_get("conflict").await;
        peer.expect_quiet().await;

        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 51, false).await;
        assert_eq!(next_scene(&updates).await.revision, 51);
        peer.expect_quiet().await;
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn same_revision_revalidates_after_conflict_but_older_reply_does_not() {
    with_peer(|mut peer, updates, worker| async move {
        peer.subscribe().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 50, false).await;
        assert_eq!(next_scene(&updates).await.revision, 50);

        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        peer.reject_get("conflict").await;
        expect_unavailable(&updates, "conflict").await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 49, false).await;
        peer.expect_quiet().await;
        assert!(updates.is_empty(), "an older snapshot cleared stale state");

        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 50, false).await;
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Revalidated
        ));

        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        peer.reject_get("conflict").await;
        expect_unavailable(&updates, "conflict").await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 50, false).await;
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Revalidated
        ));
        peer.expect_quiet().await;
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn successful_close_wins_over_a_pending_conflict_recheck() {
    with_peer(|mut peer, updates, worker| async move {
        peer.subscribe().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 50, false).await;
        assert_eq!(next_scene(&updates).await.revision, 50);

        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        peer.reject_get("conflict").await;
        expect_unavailable(&updates, "conflict").await;
        peer.expect_get().await;
        peer.event("board.closed", BOARD).await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        peer.snapshot(BOARD, 51, false).await;
        peer.event("object.updated", BOARD).await;
        peer.expect_quiet().await;
        assert!(
            updates.is_empty(),
            "a pending reply revived the closed board"
        );

        peer.event("board.opened", BOARD).await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 51, false).await;
        assert_eq!(next_scene(&updates).await.revision, 51);
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn closed_snapshot_keeps_its_scene_but_does_not_refresh_until_reopen() {
    with_peer(|mut peer, updates, worker| async move {
        peer.subscribe().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 15, true).await;
        assert!(next_scene(&updates).await.closed);
        peer.event("object.updated", BOARD).await;
        peer.expect_quiet().await;
        peer.event("board.opened", BOARD).await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 3, false).await;
        let scene = next_scene(&updates).await;
        assert_eq!(scene.revision, 3);
        assert!(!scene.closed);
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn rejects_a_snapshot_for_another_board_without_publishing_it() {
    with_peer(|mut peer, updates, worker| async move {
        peer.subscribe().await;
        peer.expect_get().await;
        peer.snapshot("brd_canonical_alias", 5, false).await;
        assert!(matches!(
            worker.await,
            Err(TransportError::WrongBoard { expected, received })
                if expected == BOARD && received == "brd_canonical_alias"
        ));
        assert!(updates.recv().await.is_err());
    });
}

#[test]
fn rejects_an_empty_board_instead_of_subscribing_to_every_board() {
    let (tx, _rx) = smol::channel::bounded(1);
    let (_answers, requests) = answer_channel();
    assert!(matches!(
        smol::block_on(follow_board(&Link::Socket("/".into()), "", tx, requests)),
        Err(TransportError::InvalidBoard)
    ));
}

#[test]
fn each_sample_and_a_retry_rebuild_open_asks_without_extra_requests() {
    fn ask(id: &str, status: &str) -> Value {
        json!({"id": id, "type": "question", "frame": {"x": 0, "y": 0, "w": 0, "h": 0}, "z": 1,
               "rev": 1, "props": {"question": "Same title?", "status": status}})
    }
    async fn sample(peer: &mut Peer, revision: u64, objects: [Value; 2]) {
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": revision, "objects": objects
        }}))
        .await;
    }
    async fn open_asks(updates: &Receiver<BoardUpdate>) -> Vec<String> {
        let scene = next_scene(updates).await;
        scene.asks.into_iter().map(|ask| ask.id).collect()
    }

    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, worker) = follow(&listener, &path).await;
        peer.subscribe().await;
        peer.expect_get().await;
        sample(&mut peer, 5, [ask("obj_a", "open"), ask("obj_b", "open")]).await;
        assert_eq!(open_asks(&updates).await, ["obj_a", "obj_b"]);
        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        sample(
            &mut peer,
            6,
            [ask("obj_a", "answered"), ask("obj_b", "open")],
        )
        .await;
        assert_eq!(open_asks(&updates).await, ["obj_b"]);
        peer.expect_quiet().await;
        drop(peer);
        assert!(worker.await.is_err());
        assert!(
            updates.recv().await.is_err(),
            "a disconnect must leave the last sample in place"
        );

        // R retries the same socket and board on a fresh subscription.
        let (mut peer, updates, worker) = follow(&listener, &path).await;
        peer.subscribe().await;
        peer.expect_get().await;
        sample(
            &mut peer,
            7,
            [ask("obj_b", "expired"), ask("obj_c", "open")],
        )
        .await;
        assert_eq!(open_asks(&updates).await, ["obj_c"]);
        peer.expect_quiet().await;
        drop(updates);
        worker.await.unwrap();
    });
}

fn ask(id: &str, rev: u64, status: &str) -> Value {
    json!({"id": id, "type": "question", "frame": {"x": 0, "y": 0, "w": 460, "h": 244}, "z": 1,
           "rev": rev, "props": {"question": "Ship it?", "status": status, "options": [
               {"id": "now", "label": "Ship now"}, {"id": "later", "label": "Later"}]}})
}

async fn load_ask(peer: &mut Peer, updates: &Receiver<BoardUpdate>) {
    peer.subscribe().await;
    peer.expect_get().await;
    peer.send(json!({"id": GET_ID, "ok": true, "result": {
        "board": BOARD, "root": "/fixture", "revision": 5, "objects": [ask("obj_a", 3, "open")]
    }}))
    .await;
    let scene = next_scene(updates).await;
    assert_eq!(
        scene
            .asks
            .iter()
            .map(|ask| (&*ask.id, ask.rev))
            .collect::<Vec<_>>(),
        [("obj_a", 3)]
    );
}

fn pick(option: &str) -> Answer {
    Answer {
        ask: "obj_a".into(),
        rev: 3,
        option: Some(option.into()),
        note: None,
        confidence: None,
        epoch: 0,
    }
}

fn step() -> QuestionStep {
    QuestionStep { viewer: "vw_answers".into(), step: 3 }
}

#[test]
fn a_lost_prompt_reply_does_not_block_answers_and_a_fresh_link_checks_the_receipt() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut board, updates, answers, worker) = follow_answering(&listener, &path).await;
        load_ask(&mut board, &updates).await;
        let link = Link::Socket(path.clone());
        let params = json!({"target":"obj_term", "text":"once", "composer":true,
            "submission":{"id":"sub_once","epoch":"live","createdAt":"2026-01-01T00:00:00Z"}});
        let (prompt, task) = easl_desktop::spawn_prompt(link.clone());
        let first_worker = smol::spawn(task);
        let original = params.clone();
        let send = smol::spawn(async move {
            prompt
                .call(
                    "send".into(),
                    "agent.prompt".into(),
                    original,
                    Duration::from_secs(2),
                )
                .await
        });
        let mut peer = Peer(BufReader::new(listener.accept().await.unwrap().0));
        assert_eq!(peer.read().await["params"], params);

        let answer = smol::spawn(async move { answers.submit(pick("later"), step()).await });
        board.expect_answer().await;
        board.answered("obj_a", 4).await;
        assert_eq!(answer.await.unwrap().rev, 4);
        board.expect_get().await;
        board.snapshot(BOARD, 6, false).await;
        assert_eq!(next_scene(&updates).await.revision, 6);

        // The host has executed the prompt but the reply never reached the client.
        drop(peer);
        assert!(matches!(send.await, Err(TransportError::Unconfirmed)));
        first_worker.await;
        let (prompt, task) = easl_desktop::spawn_prompt(link);
        let fresh_worker = smol::spawn(task);
        let mut query = params.clone();
        query["reconcile"] = json!(true);
        let check = smol::spawn(async move {
            prompt
                .call(
                    "check".into(),
                    "agent.prompt".into(),
                    query,
                    Duration::from_secs(2),
                )
                .await
        });
        let mut fresh = Peer(BufReader::new(listener.accept().await.unwrap().0));
        let mut received = fresh.read().await;
        assert_eq!(received["method"], "agent.prompt");
        assert_eq!(
            received["params"]
                .as_object_mut()
                .unwrap()
                .remove("reconcile"),
            Some(json!(true))
        );
        assert_eq!(received["params"], params);
        fresh
            .send(json!({"id":"check","ok":true,"result":{"delivery":"typed"}}))
            .await;
        assert_eq!(check.await.unwrap()["delivery"], "typed");
        fresh_worker.await;
        drop(updates);
        worker.await.unwrap();
    });
}

#[cfg(feature = "viewer")]
#[test]
fn a_window_recovers_its_snapshotted_chips_and_hears_live_outcomes_from_other_boards() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path));
        follower.set_viewer("vw_origin");
        let (mut peer, updates, _, _, worker) = connect(
            &mut follower,
            &listener,
            BoardTarget::Explicit(BOARD.into()),
        )
        .await;
        peer.subscribe_host().await;
        let get = peer.read().await;
        assert_eq!(get["method"], "board.get");
        assert_eq!(
            get["params"],
            json!({"board": BOARD, "viewer": "vw_origin"})
        );
        let receipt = json!({
            "event":"composer.returned","viewer":"vw_origin","terminal":"obj_term","ids":["men_first"]
        });
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board":BOARD,"root":"/fixture","revision":1,"objects":[],"composerReceipts":[receipt]
        }}))
        .await;
        next_scene(&updates).await;
        assert!(
            matches!(updates.recv().await.unwrap(), BoardUpdate::ComposerReceipts(outcomes)
            if outcomes[0].ids == ["men_first"])
        );
        peer.send(json!({"event":"composer.submitted","board":OTHER,
            "data":{"viewer":"vw_other","terminal":"obj_term","ids":["men_ignore"]}}))
            .await;
        peer.send(json!({"event":"composer.submitted","board":OTHER,
            "data":{"viewer":"vw_origin","terminal":"obj_term","ids":["men_second"]}}))
            .await;
        assert!(
            matches!(updates.recv().await.unwrap(), BoardUpdate::ComposerReceipts(outcomes)
            if outcomes[0].ids == ["men_second"] && outcomes[0].event == "composer.submitted")
        );
        drop(updates);
        worker.await;
    });
}

#[test]
fn an_answer_is_one_object_update_that_the_board_then_shows() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        load_ask(&mut peer, &updates).await;
        peer.expect_quiet().await;

        let submitted = smol::spawn(async move { answers.submit(pick("later"), step()).await });
        // The exact API v2 request: the user is the host's default actor, so there is no caller,
        // and a host that names no opening of the board is sent no board and no opening.
        let request = peer.expect_answer().await;
        assert_eq!(
            request,
            json!({"id": ANSWER_ID, "method": "object.update", "params": {
                "id": "obj_a", "rev": 3,
                "props": {"status": "answered", "answer": {"option": "later"}}
            }})
        );
        // The host's event can precede its reply; both are read.
        peer.event("object.updated", BOARD).await;
        peer.answered("obj_a", 4).await;
        assert_eq!(
            submitted.await.unwrap(),
            Answered {
                ask: "obj_a".into(),
                rev: 4
            }
        );
        // One refresh for the event and the answer together, and the ask has left.
        peer.expect_get().await;
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": 6, "objects": [ask("obj_a", 4, "answered")]
        }}))
        .await;
        assert!(next_scene(&updates).await.asks.is_empty());
        peer.expect_quiet().await;
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn an_answer_reads_the_board_again_even_without_the_hosts_event() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        load_ask(&mut peer, &updates).await;
        let submitted = smol::spawn(async move { answers.submit(pick("now"), step()).await });
        peer.expect_answer().await;
        peer.answered("obj_a", 4).await;
        submitted.await.unwrap();
        peer.expect_get().await;
        peer.snapshot("brd_live", 6, false).await;
        assert!(next_scene(&updates).await.asks.is_empty());
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn a_note_and_an_option_travel_together_and_an_empty_answer_never_leaves() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        load_ask(&mut peer, &updates).await;

        let nothing = Answer {
            option: None,
            note: None,
            ..pick("")
        };
        assert!(matches!(
            answers.submit(nothing, step()).await,
            Err(TransportError::EmptyAnswer)
        ));
        peer.expect_quiet().await;

        let both = Answer {
            note: Some("after the \"freeze\"\nplease".into()),
            ..pick("later")
        };
        let note_only = Answer {
            option: None,
            note: Some("neither".into()),
            ..pick("")
        };
        let first = smol::spawn({
            let answers = answers.clone();
            async move { answers.submit(both, step()).await }
        });
        let request = peer.expect_answer().await;
        assert_eq!(
            request["params"]["props"],
            json!({"status": "answered", "answer": {
                "option": "later", "note": "after the \"freeze\"\nplease"
            }})
        );
        peer.answered("obj_a", 4).await;
        first.await.unwrap();
        peer.expect_get().await;
        peer.snapshot("brd_live", 6, false).await;
        next_scene(&updates).await;

        let second = smol::spawn(async move { answers.submit(note_only, step()).await });
        let request = peer.expect_answer().await;
        assert_eq!(
            request["params"]["props"],
            json!({"status": "answered", "answer": {"note": "neither"}})
        );
        peer.answered("obj_a", 5).await;
        second.await.unwrap();
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn a_confidence_a_dismissal_and_an_archive_go_with_the_revision_they_were_made_for() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        load_ask(&mut peer, &updates).await;
        let answered = |props: Value| {
            json!({"id": ANSWER_ID, "ok": true, "result": {"object": {"id": "obj_a", "rev": 4, "props": props}}})
        };

        let sure = smol::spawn({
            let answers = answers.clone();
            async move { answers.submit(Answer { confidence: Some(85), ..pick("now") }, step()).await }
        });
        let request = peer.expect_answer().await;
        assert_eq!(request["params"]["props"]["answer"], json!({"option": "now", "confidence": 0.85}));
        peer.send(answered(json!({"status": "answered"}))).await;
        assert_eq!(sure.await.unwrap().rev, 4);
        peer.expect_get().await;
        peer.snapshot("brd_live", 5, false).await;

        for (archive, wrote, done) in [
            (false, json!({"status": "cancelled"}), json!({"status": "cancelled"})),
            (true, json!({"archived": true}), json!({"status": "expired", "archived": true})),
        ] {
            let closing = Closing { ask: "obj_a".into(), rev: 3, epoch: 0, archive };
            let sent = smol::spawn({
                let answers = answers.clone();
                async move { answers.close(closing, step()).await }
            });
            let request = peer.expect_answer().await;
            assert_eq!(request["params"]["rev"], 3);
            assert_eq!(request["params"]["props"], wrote);
            peer.send(answered(done)).await;
            assert_eq!(sent.await.unwrap().rev, 4);
            peer.expect_get().await;
            peer.snapshot("brd_live", 5, false).await;
        }
        // One made in an earlier opening of the board never leaves.
        let late = Closing { ask: "obj_a".into(), rev: 3, epoch: 7, archive: false };
        assert!(matches!(answers.close(late, step()).await, Err(TransportError::Unsent)));
        peer.expect_quiet().await;
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn a_host_refusal_reaches_the_answer_and_leaves_the_link_following() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        load_ask(&mut peer, &updates).await;
        for (code, message, stale) in [
            (
                "invalid_params",
                "question obj_a is answered: only archived, keep, and archiveAfter can change",
                true,
            ),
            (
                "conflict",
                "rev mismatch on update; re-read and retry",
                true,
            ),
            ("not_found", "object obj_a", true),
            ("unavailable", "app not running", false),
        ] {
            let attempt = smol::spawn({
                let answers = answers.clone();
                async move { answers.submit(pick("now"), step()).await }
            });
            peer.expect_answer().await;
            peer.refuse_answer(code, message).await;
            match attempt.await {
                Err(TransportError::Server {
                    code: got,
                    message: said,
                }) => assert_eq!((got.as_str(), said.as_str()), (code, message)),
                other => panic!("expected the host's refusal, got {other:?}"),
            }
            // A refusal over the ask's state means the board it was answered from is not the
            // host's, and the board is read again; the same board publishes nothing.
            if stale {
                peer.expect_get().await;
                peer.snapshot("brd_live", 5, false).await;
            }
        }
        // The same link still follows the board, and nothing else was written.
        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        peer.snapshot("brd_live", 6, false).await;
        next_scene(&updates).await;
        peer.expect_quiet().await;
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn a_stale_refusal_reads_the_board_again_and_the_retry_names_the_revision_it_shows() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        load_ask(&mut peer, &updates).await;
        let first = smol::spawn({
            let answers = answers.clone();
            async move { answers.submit(pick("now"), step()).await }
        });
        peer.expect_answer().await;
        peer.refuse_answer("conflict", "rev mismatch on update; re-read and retry")
            .await;
        assert!(matches!(
            first.await,
            Err(TransportError::Server { code, .. }) if code == "conflict"
        ));
        // No event announced the edit that the host refused the answer over: the refusal itself
        // reads the board, which shows the question's new revision.
        peer.expect_get().await;
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": 6, "objects": [ask("obj_a", 4, "open")]
        }}))
        .await;
        assert_eq!(next_scene(&updates).await.asks[0].rev, 4);
        let retry = smol::spawn(async move {
            answers
                .submit(Answer {
                    rev: 4,
                    ..pick("now")
                }, step())
                .await
        });
        let request = peer.expect_answer().await;
        assert_eq!(request["params"]["rev"], 4);
        peer.answered("obj_a", 5).await;
        assert_eq!(retry.await.unwrap().rev, 5);
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn answers_still_queued_when_the_link_ends_are_unsent_not_left_waiting() {
    // The link fails, or the viewer drops it to reconnect.
    for fails in [true, false] {
        let (_dir, path, listener) = listen();
        within_deadline(async {
            let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
            load_ask(&mut peer, &updates).await;
            // A read is in flight, so the answer waits its turn behind it.
            peer.event("object.updated", BOARD).await;
            peer.expect_get().await;
            let mut queued = Box::pin(answers.submit(pick("now"), step()));
            assert!(future::poll_once(&mut queued).await.is_none());
            if fails {
                drop(peer);
                assert!(worker.await.is_err());
            } else {
                drop(updates);
                worker.await.unwrap();
            }
            // A surviving sender keeps the queue open, and the answer resolves all the same.
            assert!(matches!(queued.await, Err(TransportError::Unsent)));
            assert!(matches!(
                answers.submit(pick("now"), step()).await,
                Err(TransportError::Unsent)
            ));
        });
    }
}

#[test]
fn an_answer_waiting_its_turn_is_not_written_to_a_board_that_closed_meanwhile() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        load_ask(&mut peer, &updates).await;
        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        let mut queued = Box::pin(answers.submit(pick("now"), step()));
        assert!(future::poll_once(&mut queued).await.is_none());
        // The host closes the board, then replies to the read it took before.
        peer.event("board.closed", BOARD).await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        peer.snapshot(BOARD, 6, false).await;
        assert!(matches!(queued.await, Err(TransportError::Unsent)));
        peer.expect_quiet().await;

        // Once the board reopens, answers composed in it go out again.
        peer.event("board.opened", BOARD).await;
        peer.expect_get().await;
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": 7, "objects": [ask("obj_a", 3, "open")]
        }}))
        .await;
        let epoch = next_scene(&updates).await.epoch;
        let retry = smol::spawn(async move {
            answers
                .submit(Answer {
                    epoch,
                    ..pick("now")
                }, step())
                .await
        });
        peer.expect_answer().await;
        peer.answered("obj_a", 4).await;
        retry.await.unwrap();
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn every_answer_waiting_its_turn_when_the_board_closes_is_unsent_at_once() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        load_ask(&mut peer, &updates).await;
        // A read is in flight, and the host holds its reply: six answers wait their turn behind it,
        // more than a queue with room for four would take.
        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        let waiting: Vec<_> = (0..6)
            .map(|n| {
                let answers = answers.clone();
                smol::spawn(async move {
                    answers
                        .submit(Answer {
                            ask: format!("obj_{n}"),
                            ..pick("now")
                        }, step())
                        .await
                })
            })
            .collect();
        Timer::after(Duration::from_millis(50)).await;
        // The host closes the board, and still holds the read.
        peer.event("board.closed", BOARD).await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        let closed = Instant::now();
        for (n, answer) in waiting.into_iter().enumerate() {
            let outcome = future::or(async { Some(answer.await) }, async {
                Timer::at(closed + Duration::from_millis(250)).await;
                None
            })
            .await;
            assert!(
                matches!(outcome, Some(Err(TransportError::Unsent))),
                "answer {n} after the close: {outcome:?}"
            );
        }
        // Once the read comes, nothing is written.
        peer.snapshot(BOARD, 6, false).await;
        peer.expect_quiet().await;
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn an_answer_from_before_the_board_closed_is_never_written_to_the_board_that_reopens() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        load_ask(&mut peer, &updates).await;
        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        let mut queued = Box::pin(answers.submit(pick("now"), step()));
        assert!(future::poll_once(&mut queued).await.is_none());
        // The host closes the board, restores another question with the same ID and revision,
        // and opens it again, all before it replies to the read it took first.
        peer.event("board.closed", BOARD).await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        peer.event("board.opened", BOARD).await;
        peer.snapshot(BOARD, 6, false).await;
        peer.expect_get().await;
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": 2, "objects": [ask("obj_a", 3, "open")]
        }}))
        .await;
        let reopened = next_scene(&updates).await;
        assert_eq!(reopened.asks[0].rev, 3);
        assert_ne!(
            reopened.epoch, 0,
            "the board that reopened is another opening"
        );
        // The answer that waited went unsent when the board closed, and nothing reaches the host.
        peer.expect_quiet().await;
        assert!(matches!(queued.await, Err(TransportError::Unsent)));
        // Nor does one composed before the close that comes only now.
        assert!(matches!(
            answers.submit(pick("now"), step()).await,
            Err(TransportError::Unsent)
        ));
        peer.expect_quiet().await;
        // One composed in the board as it reopened goes.
        let epoch = reopened.epoch;
        let retry = smol::spawn(async move {
            answers
                .submit(Answer {
                    epoch,
                    ..pick("now")
                }, step())
                .await
        });
        peer.expect_answer().await;
        peer.answered("obj_a", 4).await;
        retry.await.unwrap();
        drop(updates);
        worker.await.unwrap();
    });
}

/// The review of the answer path held the host's messages back from the viewer while the host
/// closed the board and opened it again with the opposite question at the same ID and revision:
/// the answer that went meanwhile answered that question. To a host that names its openings, an
/// answer names the board and the opening that its snapshot came from, so the host itself refuses
/// one that reaches it once the board has closed since; and that refusal, which reaches the link
/// after the close, says that nothing was written.
#[test]
fn an_answer_names_its_board_and_opening_and_a_refusal_after_the_opening_ended_is_unsent() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        peer.subscribe().await;
        peer.expect_get().await;
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": 5, "opening": "first",
            "objects": [ask("obj_a", 3, "open")]
        }}))
        .await;
        next_scene(&updates).await;
        let sent = smol::spawn({
            let answers = answers.clone();
            async move { answers.submit(pick("now"), step()).await }
        });
        assert_eq!(
            peer.expect_answer().await,
            json!({"id": ANSWER_ID, "method": "object.update", "params": {
                "id": "obj_a", "board": BOARD, "opening": "first", "viewer": "vw_answers", "step": 3, "rev": 3,
                "props": {"status": "answered", "answer": {"option": "now"}}
            }})
        );
        // The host had closed the board and opened it again before the answer reached it.
        peer.event("board.closed", BOARD).await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        peer.event("board.opened", BOARD).await;
        peer.refuse_answer(
            "conflict",
            "board brd_live has closed and opened again since opening first: read it again",
        )
        .await;
        assert!(matches!(sent.await, Err(TransportError::Unsent)));
        // The board as it opened again names its new opening, which the next answer names.
        peer.expect_get().await;
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": 5, "opening": "second",
            "objects": [ask("obj_a", 3, "open")]
        }}))
        .await;
        let epoch = next_scene(&updates).await.epoch;
        let again = smol::spawn(async move {
            answers
                .submit(Answer {
                    epoch,
                    ..pick("later")
                }, step())
                .await
        });
        let request = peer.expect_answer().await;
        assert_eq!(
            (&request["params"]["board"], &request["params"]["opening"]),
            (&json!(BOARD), &json!("second"))
        );
        peer.answered("obj_a", 4).await;
        again.await.unwrap();
        drop(updates);
        worker.await.unwrap();
    });
}

/// The review of the answer path held the host's lifecycle events back from the viewer while the
/// host closed the board and opened it again: two snapshots named the openings `first` and
/// `second`, both in the link's first opening, and an answer composed in `first` went out naming
/// `second`. A snapshot that names another opening than the last is a new opening, whatever its
/// revision and before the events that say so come: what was composed or queued in the last is
/// unsent, and only an answer composed in it names it.
#[test]
fn a_snapshot_naming_another_opening_is_a_new_opening_before_its_events_come() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        let opening = |revision: u64, opening: &str| {
            json!({"id": GET_ID, "ok": true, "result": {
                "board": BOARD, "root": "/fixture", "revision": revision, "opening": opening,
                "objects": [ask("obj_a", 3, "open")]
            }})
        };
        peer.subscribe().await;
        peer.expect_get().await;
        peer.send(opening(5, "first")).await;
        let first = next_scene(&updates).await.epoch;
        // A read is in flight, and an answer composed in `first` waits its turn behind it.
        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        let mut queued = Box::pin(answers.submit(Answer {
            epoch: first,
            ..pick("now")
        }, step()));
        assert!(future::poll_once(&mut queued).await.is_none());
        // The host has closed the board and opened it again; its events have yet to come.
        peer.send(opening(6, "second")).await;
        let second = next_scene(&updates).await.epoch;
        assert!(
            second > first,
            "the board as it opened again is another opening"
        );
        assert!(matches!(queued.await, Err(TransportError::Unsent)));
        assert!(matches!(
            answers
                .submit(Answer {
                    epoch: first,
                    ..pick("now")
                }, step())
                .await,
            Err(TransportError::Unsent)
        ));
        peer.expect_quiet().await;
        // An answer composed in `second` names it.
        let sent = smol::spawn({
            let answers = answers.clone();
            async move {
                answers
                    .submit(Answer {
                        epoch: second,
                        ..pick("later")
                    }, step())
                    .await
            }
        });
        let request = peer.expect_answer().await;
        assert_eq!(request["params"]["opening"], json!("second"));
        peer.answered("obj_a", 4).await;
        sent.await.unwrap();
        // Another opening shows, though its revisions count from below the last's.
        peer.expect_get().await;
        peer.send(opening(2, "third")).await;
        let third = next_scene(&updates).await;
        assert!(third.epoch > second && third.revision == 2);
        drop(updates);
        worker.await.unwrap();
    });
}

/// The review of the answer path found the link publishing the snapshot of a new opening of the
/// board before it dropped every answer that waited its turn: an answer composed in that very
/// snapshot, which the viewer can send as soon as it takes it, could be dropped with them as stale.
/// Only the answers composed in an opening that has ended go unsent; one composed in the opening
/// that the link publishes keeps its turn, and goes.
#[test]
fn an_answer_composed_in_the_opening_the_link_publishes_is_not_dropped_as_stale() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        // A viewer that holds one update at a time, as the Follower's does.
        let (tx, updates) = smol::channel::bounded(1);
        let (answers, requests) = answer_channel();
        let link = Link::Socket(path.clone());
        let worker = smol::spawn(async move { follow_board(&link, BOARD, tx, requests).await });
        let (stream, _) = listener.accept().await.unwrap();
        let mut peer = Peer(BufReader::new(stream));
        let opening = |revision: u64, opening: &str| {
            json!({"id": GET_ID, "ok": true, "result": {
                "board": BOARD, "root": "/fixture", "revision": revision, "opening": opening,
                "objects": [ask("obj_a", 3, "open")]
            }})
        };
        peer.subscribe().await;
        peer.expect_get().await;
        peer.send(opening(5, "first")).await;
        let first = next_scene(&updates).await.epoch;
        // The viewer has yet to take the next snapshot of `first` when the host's snapshot of
        // another opening comes, so the link waits to publish it.
        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        peer.send(opening(6, "first")).await;
        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        peer.send(opening(7, "second")).await;
        Timer::after(Duration::from_millis(50)).await;
        // An answer composed in `second` reaches the link as the viewer takes what came before it,
        // and so as the link publishes `second`.
        let mut sent = Box::pin(answers.submit(Answer {
            epoch: first + 1,
            ..pick("later")
        }, step()));
        assert!(future::poll_once(&mut sent).await.is_none());
        assert_eq!(next_scene(&updates).await.revision, 6);
        let second = next_scene(&updates).await;
        assert_eq!(
            second.epoch,
            first + 1,
            "the board as it opened again is another opening"
        );
        let request = future::or(peer.expect_answer(), async {
            panic!(
                "the answer composed in the opening the link published was dropped: {:?}",
                (&mut sent).await
            )
        })
        .await;
        assert_eq!(request["params"]["opening"], json!("second"));
        peer.answered("obj_a", 4).await;
        sent.await.unwrap();
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn each_opening_of_the_board_on_one_link_is_a_new_epoch() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        load_ask(&mut peer, &updates).await;
        // An answer that the host records, before it closes the board and opens it restored.
        let sent = smol::spawn({
            let answers = answers.clone();
            async move { answers.submit(pick("now"), step()).await }
        });
        peer.expect_answer().await;
        peer.answered("obj_a", 4).await;
        sent.await.unwrap();
        peer.expect_get().await;
        peer.event("board.closed", BOARD).await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        peer.event("board.opened", BOARD).await;
        // The reply to the read that the answer asked for is from before the close: dropped.
        peer.snapshot(BOARD, 6, false).await;
        peer.expect_get().await;
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": 5, "objects": [ask("obj_a", 3, "open")]
        }}))
        .await;
        // The restored board has the ask open, in an epoch after the one the answer went in, which
        // is how the viewer knows the answer never reached it; and it can be answered again.
        let restored = next_scene(&updates).await;
        assert!(restored.epoch > 0 && restored.asks[0].rev == 3);
        let epoch = restored.epoch;
        let again = smol::spawn(async move {
            answers
                .submit(Answer {
                    epoch,
                    ..pick("now")
                }, step())
                .await
        });
        peer.expect_answer().await;
        peer.answered("obj_a", 4).await;
        again.await.unwrap();
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn a_refusal_over_the_ask_reads_the_board_at_once_even_after_a_slow_read() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        peer.subscribe().await;
        peer.expect_get().await;
        // A slow read, after which the viewer rests a second before it reads again.
        Timer::after(Duration::from_millis(400)).await;
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": 5, "objects": [ask("obj_a", 3, "open")]
        }}))
        .await;
        next_scene(&updates).await;
        let attempt = smol::spawn(async move { answers.submit(pick("now"), step()).await });
        peer.expect_answer().await;
        let refused = Instant::now();
        peer.refuse_answer("conflict", "rev mismatch on update; re-read and retry")
            .await;
        // The user waits to see the ask as the host has it: the read does not rest.
        peer.expect_get().await;
        let waited = refused.elapsed();
        assert!(waited < Duration::from_millis(150), "{waited:?}");
        assert!(matches!(
            attempt.await,
            Err(TransportError::Server { code, .. }) if code == "conflict"
        ));
        drop(updates);
        worker.await.unwrap();
    });
}

#[test]
fn a_link_that_fails_mid_answer_says_it_is_unconfirmed_and_ends() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        load_ask(&mut peer, &updates).await;
        let attempt = smol::spawn({
            let answers = answers.clone();
            async move { answers.submit(pick("now"), step()).await }
        });
        peer.expect_answer().await;
        drop(peer);
        assert!(matches!(attempt.await, Err(TransportError::Unconfirmed)));
        assert!(worker.await.is_err());
        // The worker is gone: nothing more is queued for a link that cannot carry it.
        assert!(matches!(
            answers.submit(pick("now"), step()).await,
            Err(TransportError::Unsent)
        ));
        assert!(updates.recv().await.is_err());
    });
}

#[test]
fn a_reply_for_another_object_or_an_unanswered_question_is_not_taken_for_the_answer() {
    for reply in [
        json!({"id": ANSWER_ID, "ok": true, "result": {"object": {
            "id": "obj_other", "type": "question", "rev": 4, "props": {"status": "answered"}}}}),
        json!({"id": ANSWER_ID, "ok": true, "result": {"object": {
            "id": "obj_a", "type": "question", "rev": 4, "props": {"status": "open"}}}}),
        json!({"id": ANSWER_ID, "ok": true, "result": {}}),
        json!({"id": "another", "ok": true, "result": {}}),
        json!({"id": ANSWER_ID, "ok": true}),
    ] {
        let (_dir, path, listener) = listen();
        within_deadline(async {
            let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
            load_ask(&mut peer, &updates).await;
            let attempt = smol::spawn(async move { answers.submit(pick("now"), step()).await });
            peer.expect_answer().await;
            peer.send(reply.clone()).await;
            assert!(
                matches!(attempt.await, Err(TransportError::Unconfirmed)),
                "{reply}"
            );
            assert!(matches!(
                worker.await,
                Err(TransportError::InvalidReply(_) | TransportError::Json(_))
            ));
        });
    }
}

#[test]
fn answers_queue_behind_each_other_and_each_gets_its_own_reply() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let (mut peer, updates, answers, worker) = follow_answering(&listener, &path).await;
        load_ask(&mut peer, &updates).await;
        let first = smol::spawn({
            let answers = answers.clone();
            async move { answers.submit(pick("now"), step()).await }
        });
        let second = smol::spawn({
            let answers = answers.clone();
            async move {
                answers
                    .submit(Answer {
                        ask: "obj_b".into(),
                        rev: 7,
                        ..pick("later")
                    }, step())
                    .await
            }
        });
        assert_eq!(peer.expect_answer().await["params"]["id"], "obj_a");
        // The second waits for the first's verdict: nothing is written meanwhile.
        peer.expect_quiet().await;
        peer.refuse_answer("unavailable", "app not running").await;
        assert!(matches!(first.await, Err(TransportError::Server { .. })));
        assert_eq!(peer.expect_answer().await["params"]["id"], "obj_b");
        peer.answered("obj_b", 8).await;
        assert_eq!(second.await.unwrap().ask, "obj_b");
        drop(updates);
        worker.await.unwrap();
    });
}

/// A [`Follower`] link to `target` through `listener`, its worker run as the viewer runs it.
async fn connect(
    follower: &mut Follower,
    listener: &UnixListener,
    target: BoardTarget,
) -> (Peer, Receiver<BoardUpdate>, Host, Answers, Task<()>) {
    let (updates, host, answers, worker) = follower.connect(target);
    let worker = smol::spawn(worker);
    let (stream, _) = listener.accept().await.unwrap();
    (Peer(BufReader::new(stream)), updates, host, answers, worker)
}

fn open_board(id: &str, title: &str, root: Option<&str>, objects: Option<u64>) -> OpenBoard {
    OpenBoard {
        id: id.into(),
        title: title.into(),
        root: root.map(str::to_owned),
        objects,
    }
}

/// A `board.list` result as easld and the Mac app write it: the boards open on the host, among
/// those a viewer cannot follow: stored but closed, closing, archived (their root is gone), or
/// another host's that the Mac app shows.
fn listing() -> Value {
    json!([
        {"board": "brd_remote", "root": "/remote/r", "title": "Remote", "open": true, "remote": true},
        {"board": "brd_archived", "root": "/gone/a", "archived": true, "open": true, "objects": 2},
        {"board": "brd_stored", "root": "/stored/s", "archived": false, "open": false, "objects": 4},
        {"board": "brd_unsaid", "root": "/unsaid/u"},
        {"board": "brd_closing", "root": "/closing/c", "open": true, "closed": true},
        {"board": BOARD, "root": "/work/live/", "archived": false, "open": true, "objects": 7,
         "updatedAt": "2026-12-13T00:00:00Z", "repo": "/work/.git", "worktrees": []},
        {"board": OTHER, "root": "/work/other", "title": "Other", "open": true},
        {"board": "brd_root", "root": "/", "open": true, "objects": 0},
    ])
}

/// The boards of [`listing`] that a viewer can follow, in the host's order, each titled by its
/// title, else the last part of its root, else its ID.
fn open_boards() -> [OpenBoard; 3] {
    [
        open_board(BOARD, "live", Some("/work/live/"), Some(7)),
        open_board(OTHER, "Other", Some("/work/other"), None),
        open_board("brd_root", "brd_root", Some("/"), Some(0)),
    ]
}

/// Discovery lists the host's boards once the link has subscribed to every board's events, and
/// follows the first open one; the switcher lists them again over the same connection.
#[test]
fn discovery_follows_the_first_open_board_and_the_switcher_lists_on_the_same_connection() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path.clone()));
        let (mut peer, updates, host, _answers, worker) =
            connect(&mut follower, &listener, BoardTarget::Discover).await;
        peer.subscribe_host().await;
        peer.list(listing()).await;
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(Some(board)) if board == open_boards()[0]
        ));
        peer.expect_get().await;
        peer.snapshot(BOARD, 3, false).await;
        assert_eq!(next_scene(&updates).await.revision, 3);

        // Every board's events reach the link, and only the board it follows is read again.
        peer.event("object.updated", OTHER).await;
        peer.event("board.closed", "brd_stored").await;
        peer.expect_quiet().await;
        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 4, false).await;
        assert_eq!(next_scene(&updates).await.revision, 4);

        let listed = smol::spawn({
            let host = host.clone();
            async move { host.list().await }
        });
        peer.list(listing()).await;
        assert_eq!(listed.await.unwrap(), open_boards());
        future::or(
            async {
                listener.accept().await.unwrap();
                panic!("the switcher opened a second connection");
            },
            peer.expect_quiet(),
        )
        .await;
        drop(updates);
        worker.await;
        assert!(matches!(
            host.list().await,
            Err(TransportError::Io {
                action: "list boards",
                ..
            })
        ));
    });
}

#[test]
fn closing_the_last_view_leaves_the_host_available_without_following_a_board() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path));
        let (mut peer, updates, host, _answers, worker) =
            connect(&mut follower, &listener, BoardTarget::HostOnly).await;
        peer.subscribe_host().await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Selected(None)));
        peer.event("board.opened", BOARD).await;
        peer.event("object.updated", BOARD).await;
        peer.expect_quiet().await;

        let listed = smol::spawn({
            let host = host.clone();
            async move { host.list().await }
        });
        peer.list(listing()).await;
        let board = listed.await.unwrap().remove(0);
        let _answers = host.switch(board).unwrap();
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(Some(board)) if board.id == BOARD
        ));
        peer.expect_get().await;
        peer.snapshot(BOARD, 4, false).await;
        assert_eq!(next_scene(&updates).await.revision, 4);
        drop(updates);
        worker.await;
    });
}

#[test]
fn a_new_board_opens_on_the_existing_link_but_selection_is_explicit() {
    const ROOT: &str = "/scratch/New Board";
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path));
        let (mut peer, updates, host, _answers, worker) =
            connect(&mut follower, &listener, BoardTarget::Discover).await;
        peer.subscribe_host().await;
        peer.list(json!([])).await;
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(None)
        ));

        let mut opened = Box::pin(host.open_board(ROOT.into()));
        assert!(future::poll_once(&mut opened).await.is_none());
        let id = peer
            .expect_lifecycle("board.open", json!({"root": ROOT}))
            .await;
        peer.event("board.opened", BOARD).await;
        peer.send(json!({"id": id, "ok": true, "result": {
            "board": BOARD, "root": ROOT, "objects": 0
        }}))
        .await;
        let Opened { board, worktree, region } = opened.await.unwrap();
        assert_eq!((&board, worktree, region), (&open_board(BOARD, "New Board", Some(ROOT), Some(0)), None, None));

        let mut listed = Box::pin(host.list());
        assert!(future::poll_once(&mut listed).await.is_none());
        peer.list(json!([{"board": BOARD, "root": ROOT, "open": true, "objects": 0}]))
            .await;
        assert_eq!(listed.await.unwrap(), std::slice::from_ref(&board));
        assert!(updates.is_empty());

        let _answers = host.switch(board).unwrap();
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(Some(board)) if board.id == BOARD
        ));
        peer.expect_get().await;
        peer.snapshot(BOARD, 1, false).await;
        assert_eq!(next_scene(&updates).await.board, BOARD);
        drop(updates);
        worker.await;
    });
}

#[test]
fn restore_refusals_precede_selection_and_a_refused_open_can_be_retried() {
    const ROOT: &str = "/scratch/unreadable";
    const MESSAGE: &str = "unreadable.json: unexpected EOF\nRecovery copy: /scratch/unreadable.json.unreadable-a";
    const FAILED_ROOT: &str = "/scratch/newer";
    const FAILED_MESSAGE: &str = "newer.json: unsupported format\nRecovery copy failed: permission denied";
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path));
        let (mut peer, updates, host, _answers, worker) =
            connect(&mut follower, &listener, BoardTarget::Discover).await;
        peer.subscribe_host().await;
        let listing = json!({"boards": [{"board": BOARD, "open": true}], "refused": [
            {"root": ROOT, "message": MESSAGE}, {"root": FAILED_ROOT, "message": FAILED_MESSAGE}
        ]});
        let id = peer.expect_list().await;
        peer.send(json!({"id": id, "ok": true, "result": listing}))
            .await;
        for (expected_root, expected_message) in [(ROOT, MESSAGE), (FAILED_ROOT, FAILED_MESSAGE)] {
            assert!(matches!(
                updates.recv().await.unwrap(),
                BoardUpdate::RestoreRefused { root, message }
                    if root == expected_root && message == expected_message
            ));
        }
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(Some(board)) if board.id == BOARD
        ));
        peer.expect_get().await;
        peer.snapshot(BOARD, 1, false).await;
        assert_eq!(next_scene(&updates).await.board, BOARD);

        let mut listed = Box::pin(host.list());
        assert!(future::poll_once(&mut listed).await.is_none());
        let id = peer.expect_list().await;
        peer.send(json!({"id": id, "ok": true, "result": listing}))
            .await;
        assert_eq!(listed.await.unwrap(), [open_board(BOARD, BOARD, None, None)]);
        assert!(updates.is_empty());

        let mut refused = Box::pin(host.open_board(ROOT.into()));
        assert!(future::poll_once(&mut refused).await.is_none());
        let id = peer
            .expect_lifecycle("board.open", json!({"root": ROOT}))
            .await;
        peer.send(json!({"id": id, "ok": false, "error": {
            "code": "unavailable", "message": MESSAGE
        }}))
        .await;
        assert!(matches!(
            refused.await,
            Err(TransportError::Server { code, message }) if code == "unavailable" && message == MESSAGE
        ));
        assert!(updates.is_empty());

        let mut repaired = Box::pin(host.open_board(ROOT.into()));
        assert!(future::poll_once(&mut repaired).await.is_none());
        let id = peer
            .expect_lifecycle("board.open", json!({"root": ROOT}))
            .await;
        peer.event("board.opened", OTHER).await;
        peer.event("object.updated", BOARD).await;
        peer.send(json!({"id": id, "ok": true, "result": {
            "board": OTHER, "root": ROOT, "objects": 3,
            "worktree": {"path": "/scratch/fees", "main": false, "region": "obj_fees"}
        }}))
        .await;
        assert_eq!(repaired.await.unwrap(), Opened {
            board: open_board(OTHER, "unreadable", Some(ROOT), Some(3)),
            worktree: Some(Worktree { path: "/scratch/fees".into(), branch: None }),
            region: Some("obj_fees".into()),
        });
        peer.expect_get().await;
        peer.snapshot(BOARD, 2, false).await;
        assert_eq!(next_scene(&updates).await.revision, 2);
        drop(updates);
        worker.await;
    });
}

#[test]
fn close_keeps_sessions_and_rejects_a_stale_epoch_or_a_different_board() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path));
        let (mut peer, updates, host, _answers, worker) = connect(
            &mut follower,
            &listener,
            BoardTarget::Explicit(BOARD.into()),
        )
        .await;
        peer.subscribe_host().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 1, false).await;
        let old = next_scene(&updates).await.epoch;

        let mut listed = Box::pin(host.list());
        assert!(future::poll_once(&mut listed).await.is_none());
        let id = peer.expect_list().await;
        let mut stale = Box::pin(host.close_board(old, BOARD.into()));
        assert!(future::poll_once(&mut stale).await.is_none());
        let reply = json!({"id": id, "ok": true, "result": {"boards": []}});
        let event = json!({"event": "board.closed", "board": BOARD});
        peer.0
            .get_mut()
            .write_all(format!("{reply}\n{event}\n").as_bytes())
            .await
            .unwrap();
        assert!(listed.await.unwrap().is_empty());
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        assert!(matches!(stale.await, Err(TransportError::Unsent)));
        peer.event("board.opened", BOARD).await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 1, false).await;
        let epoch = next_scene(&updates).await.epoch;
        assert_ne!(epoch, old);
        assert!(matches!(
            host.close_board(epoch, OTHER.into()).await,
            Err(TransportError::Unsent)
        ));

        let params = json!({"board": BOARD, "endSessions": false});
        let mut refused = Box::pin(host.close_board(epoch, BOARD.into()));
        assert!(future::poll_once(&mut refused).await.is_none());
        let id = peer.expect_lifecycle("board.close", params.clone()).await;
        peer.send(json!({"id": id, "ok": false, "error": {
            "code": "conflict", "message": "a terminal is restarting"
        }}))
        .await;
        assert!(matches!(
            refused.await,
            Err(TransportError::Server { code, message })
                if code == "conflict" && message == "a terminal is restarting"
        ));
        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 2, false).await;
        assert_eq!(next_scene(&updates).await.epoch, epoch);

        let mut closed = Box::pin(host.close_board(epoch, BOARD.into()));
        assert!(future::poll_once(&mut closed).await.is_none());
        let id = peer.expect_lifecycle("board.close", params).await;
        peer.event("board.closed", BOARD).await;
        peer.send(json!({"id": id, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "kept": [{"id": "obj_terminal"}], "ended": []
        }}))
        .await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        closed.await.unwrap();
        assert!(updates.is_empty());
        drop(updates);
        worker.await;
    });
}

#[test]
fn an_invalid_close_reply_is_unconfirmed_and_queued_writes_are_unsent() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path));
        for wrong_id in [true, false] {
            let (mut peer, updates, host, _answers, worker) = connect(
                &mut follower,
                &listener,
                BoardTarget::Explicit(BOARD.into()),
            )
            .await;
            peer.subscribe_host().await;
            peer.expect_get().await;
            peer.snapshot(BOARD, 1, false).await;
            let epoch = next_scene(&updates).await.epoch;
            let mut close = Box::pin(host.close_board(epoch, BOARD.into()));
            assert!(future::poll_once(&mut close).await.is_none());
            let id = peer
                .expect_lifecycle("board.close", json!({"board": BOARD, "endSessions": false}))
                .await;
            let mut queued = Box::pin(host.open_board("/scratch/queued".into()));
            assert!(future::poll_once(&mut queued).await.is_none());

            let (id, board) = if wrong_id {
                (json!(GET_ID), BOARD)
            } else {
                (id, OTHER)
            };
            peer.send(json!({"id": id, "ok": true, "result": {"board": board}}))
                .await;
            assert!(matches!(close.await, Err(TransportError::Unconfirmed)));
            assert!(matches!(queued.await, Err(TransportError::Unsent)));
            if wrong_id {
                assert!(matches!(
                    updates.recv().await.unwrap(),
                    BoardUpdate::Ended(TransportError::InvalidReply("unexpected reply id"))
                ));
            } else {
                assert!(matches!(
                    updates.recv().await.unwrap(),
                    BoardUpdate::Ended(TransportError::WrongBoard { expected, received })
                        if expected == BOARD && received == OTHER
                ));
            }
            assert!(peer.0.fill_buf().await.unwrap().is_empty());
            worker.await;
        }
    });
}

/// The note editor reads a long note whole with `object.get`, on the link's one connection: the
/// note as the host holds it, untitled or not, a refusal, and an object that is not that note each
/// reach whoever asked, and the link goes on following its board, events heard meanwhile included.
#[test]
fn a_note_is_read_whole_on_the_same_connection_and_a_failed_read_leaves_the_link_up() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path.clone()));
        let (mut peer, updates, host, _answers, worker) = connect(
            &mut follower,
            &listener,
            BoardTarget::Explicit(BOARD.into()),
        )
        .await;
        peer.subscribe_host().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 3, false).await;
        let scene = next_scene(&updates).await;
        assert_eq!(scene.revision, 3);
        let epoch = scene.epoch;

        let read = |id: &str| {
            let (host, id) = (host.clone(), id.to_owned());
            smol::spawn(async move { host.note(epoch, id).await })
        };
        async fn expect_read(peer: &mut Peer, id: &str) {
            peer.expect_note_read(id, Some(BOARD)).await;
        }
        let markdown = "word ".repeat(400);
        let long = read("obj_long");
        expect_read(&mut peer, "obj_long").await;
        // An event before the reply is heard, and the board is read again after it.
        peer.event("object.updated", BOARD).await;
        peer.send(json!({"id": NOTE_ID, "ok": true, "result": {"object": {
            "id": "obj_long", "type": "note", "rev": 9, "z": 1,
            "frame": {"x": 0, "y": 0, "w": 280, "h": 160},
            "props": {"title": "Plan", "markdown": markdown, "color": "yellow"}
        }, "fences": []}}))
            .await;
        assert_eq!(
            long.await.unwrap(),
            NoteText {
                id: "obj_long".into(),
                rev: 9,
                title: "Plan".into(),
                markdown: markdown.clone(),
            }
        );
        peer.expect_get().await;
        peer.snapshot(BOARD, 4, false).await;
        assert_eq!(next_scene(&updates).await.revision, 4);

        let untitled = read("obj_untitled");
        expect_read(&mut peer, "obj_untitled").await;
        peer.send(json!({"id": NOTE_ID, "ok": true, "result": {"object": {
            "id": "obj_untitled", "type": "note", "rev": 2, "props": {"title": null, "markdown": 7}
        }}}))
        .await;
        assert_eq!(
            untitled.await.unwrap(),
            NoteText {
                id: "obj_untitled".into(),
                rev: 2,
                title: String::new(),
                markdown: String::new(),
            }
        );

        let gone = read("obj_gone");
        expect_read(&mut peer, "obj_gone").await;
        peer.send(json!({"id": NOTE_ID, "ok": false, "error": {
            "code": "not_found", "message": "object obj_gone"
        }}))
        .await;
        assert!(matches!(
            gone.await,
            Err(TransportError::Server { code, .. }) if code == "not_found"
        ));

        for object in [
            json!({"id": "obj_shape", "type": "shape", "rev": 2, "props": {"markdown": "no"}}),
            json!({"id": "obj_other", "type": "note", "rev": 2, "props": {"markdown": "no"}}),
        ] {
            let other = read("obj_shape");
            expect_read(&mut peer, "obj_shape").await;
            peer.send(json!({"id": NOTE_ID, "ok": true, "result": {"object": object}}))
                .await;
            assert!(matches!(other.await, Err(TransportError::InvalidReply(_))));
        }

        peer.event("object.updated", BOARD).await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 5, false).await;
        assert_eq!(next_scene(&updates).await.revision, 5);
        drop(updates);
        worker.await;
        assert!(matches!(
            host.note(epoch, "obj_long".into()).await,
            Err(TransportError::Io {
                action: "read note",
                ..
            })
        ));
    });
}

/// Two open boards hold a note of one ID and revision whose first 400 characters, all that
/// `board.get` lists of it, agree, and whose tails differ, as a board restored from another's file
/// does. A read names the board the link follows, so a host that takes a board reads that board's
/// note. A host that takes none is asked by ID alone only while it lists that board as its one open
/// board, archived ones included, before the read and after it, and the link hears of no other
/// board opening meanwhile: else the read fails as ambiguous, and the other board's tail never
/// reaches the editor.
#[test]
fn a_note_id_two_open_boards_hold_is_read_from_the_followed_board_alone() {
    let prefix = "p".repeat(400);
    let text = |board: &str| format!("{prefix} and the tail of {board}");
    // A host that takes no board with `object.get`, as API v2 hosts before scoped reads.
    async fn refuse_board(peer: &mut Peer) {
        peer.expect_note_read("obj_dup", Some(BOARD)).await;
        peer.send(json!({"id": NOTE_ID, "ok": false, "error": {
            "code": "invalid_params",
            "message": "unknown param board; object.get takes id (required), as, since"
        }}))
        .await;
    }
    let both = json!([
        {"board": OTHER, "root": "/gone/other", "archived": true, "open": true},
        {"board": BOARD, "root": "/work/live", "open": true},
    ]);
    let alone = json!([
        {"board": OTHER, "root": "/work/other", "open": false},
        {"board": BOARD, "root": "/work/live", "open": true},
    ]);
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path.clone()));
        let (mut peer, updates, host, _answers, worker) = connect(
            &mut follower,
            &listener,
            BoardTarget::Explicit(BOARD.into()),
        )
        .await;
        peer.subscribe_host().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 3, false).await;
        let epoch = next_scene(&updates).await.epoch;
        let read = || {
            let host = host.clone();
            smol::spawn(async move { host.note(epoch, "obj_dup".into()).await })
        };

        let scoped = read();
        peer.expect_note_read("obj_dup", Some(BOARD)).await;
        peer.note("obj_dup", 7, &text(BOARD)).await;
        assert_eq!(scoped.await.unwrap().markdown, text(BOARD));

        // Each refusal below is the next read's alone: no read by ID alone went out before it.
        let ambiguous = read();
        refuse_board(&mut peer).await;
        peer.list(both.clone()).await;
        assert!(matches!(
            ambiguous.await,
            Err(TransportError::AmbiguousNote)
        ));

        let legacy = read();
        refuse_board(&mut peer).await;
        peer.list(alone.clone()).await;
        peer.expect_note_read("obj_dup", None).await;
        peer.note("obj_dup", 7, &text(BOARD)).await;
        peer.list(alone.clone()).await;
        assert_eq!(legacy.await.unwrap().markdown, text(BOARD));

        // The other board opens as the read goes, and has closed again by the second listing.
        let raced = read();
        refuse_board(&mut peer).await;
        peer.list(alone.clone()).await;
        peer.expect_note_read("obj_dup", None).await;
        peer.event("board.opened", OTHER).await;
        peer.note("obj_dup", 7, &text(OTHER)).await;
        peer.event("board.closed", OTHER).await;
        peer.list(alone.clone()).await;
        assert!(matches!(raced.await, Err(TransportError::AmbiguousNote)));

        // The other board is open by the second listing, though its event has yet to come.
        let opened = read();
        refuse_board(&mut peer).await;
        peer.list(alone).await;
        peer.expect_note_read("obj_dup", None).await;
        peer.note("obj_dup", 7, &text(OTHER)).await;
        peer.list(both).await;
        assert!(matches!(opened.await, Err(TransportError::AmbiguousNote)));

        drop(updates);
        worker.await;
    });
}

/// A read is of the opening it was asked in. One on its way as the board closes and opens again
/// with the note restored, of the same ID and revision but another text, is unsent, though the
/// host replies with the text of the opening that ended; one asked in that opening once it has
/// ended never goes. The opening the link follows now reads its own note.
#[test]
fn a_note_read_of_an_opening_that_ended_never_reaches_the_editor() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path.clone()));
        let (mut peer, updates, host, _answers, worker) = connect(
            &mut follower,
            &listener,
            BoardTarget::Explicit(BOARD.into()),
        )
        .await;
        peer.subscribe_host().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 3, false).await;
        let first = next_scene(&updates).await.epoch;
        let read = |epoch: u64| {
            let host = host.clone();
            smol::spawn(async move { host.note(epoch, "obj_note".into()).await })
        };

        let held = read(first);
        peer.expect_note_read("obj_note", Some(BOARD)).await;
        peer.event("board.closed", BOARD).await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        peer.event("board.opened", BOARD).await;
        peer.note("obj_note", 7, "the text of the opening that ended")
            .await;
        assert!(matches!(held.await, Err(TransportError::Unsent)));
        peer.expect_get().await;
        peer.snapshot(BOARD, 7, false).await;
        let second = next_scene(&updates).await.epoch;
        assert!(
            second > first,
            "the board as it opened again is another opening"
        );

        // The next line on the wire is the read asked in `second`: none went for `first`.
        assert!(matches!(read(first).await, Err(TransportError::Unsent)));
        let restored = read(second);
        peer.expect_note_read("obj_note", Some(BOARD)).await;
        peer.note("obj_note", 7, "the restored text").await;
        assert_eq!(restored.await.unwrap().markdown, "the restored text");

        drop(updates);
        worker.await;
    });
}

/// The host writes what is mentioned for the agent in a terminal. A read whose board closes and opens
/// again is unsent, though the host answers it, and one whose reader gave up while another request was on
/// the wire, as on its deadline, never goes to the host.
#[test]
fn mentions_are_read_as_text_in_the_opening_that_they_are_staged_in() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path.clone()));
        let (mut peer, updates, host, _answers, worker) = connect(
            &mut follower,
            &listener,
            BoardTarget::Explicit(BOARD.into()),
        )
        .await;
        peer.subscribe_host().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 3, false).await;
        let first = next_scene(&updates).await.epoch;
        let staged = json!([{"id": "men_1", "target": {"kind": "object", "object": "obj_a"}, "label": "a", "stagedAt": 1, "edited": false}]);
        let read = || {
            let (host, staged) = (host.clone(), staged.clone());
            smol::spawn(async move { host.mentions(first, staged, "obj_term".into()).await })
        };
        async fn expect(peer: &mut Peer, staged: &Value) -> Value {
            let request = peer.read().await;
            assert_eq!(request["method"], "tray.render");
            assert_eq!(request["params"], json!({"board": BOARD, "staged": staged, "caller": "obj_term"}));
            request["id"].clone()
        }

        let text = read();
        let rpc = expect(&mut peer, &staged).await;
        peer.send(json!({"id": rpc, "ok": true, "result": {"context": "<canvas-mentions>"}})).await;
        assert_eq!(text.await.unwrap(), "<canvas-mentions>");

        let refused = read();
        let rpc = expect(&mut peer, &staged).await;
        peer.send(json!({"id": rpc, "ok": false, "error": {"code": "invalid_params", "message": "unknown method tray.render"}})).await;
        assert!(matches!(refused.await, Err(TransportError::Server { message, .. }) if message == "unknown method tray.render"));

        let mut busy = Box::pin(host.note(first, "obj_busy".into()));
        assert!(future::poll_once(&mut busy).await.is_none());
        peer.expect_note_read("obj_busy", Some(BOARD)).await;
        let mut dropped = Box::pin(host.mentions(first, staged.clone(), "obj_term".into()));
        assert!(future::poll_once(&mut dropped).await.is_none());
        drop(dropped);
        peer.note("obj_busy", 1, "busy").await;
        assert_eq!(busy.await.unwrap().markdown, "busy");
        peer.expect_quiet().await;

        let held = read();
        let rpc = expect(&mut peer, &staged).await;
        peer.event("board.closed", BOARD).await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        peer.event("board.opened", BOARD).await;
        peer.send(json!({"id": rpc, "ok": true, "result": {"context": "the board that closed"}})).await;
        assert!(matches!(held.await, Err(TransportError::Unsent)));
        peer.expect_get().await;
        peer.snapshot(BOARD, 7, false).await;
        assert!(next_scene(&updates).await.epoch > first);

        drop(updates);
        worker.await;
    });
}

async fn code_verdict(
    updates: &Receiver<BoardUpdate>, epoch: u64, request: u64,
) -> Result<CodeLocation, TransportError> {
    match updates.recv().await.unwrap() {
        BoardUpdate::CodeLocation { epoch: got_epoch, request: got_request, result } => {
            assert_eq!((got_epoch, got_request), (epoch, request));
            result
        }
        other => panic!("expected a code verdict, got {other:?}"),
    }
}

#[test]
fn code_validation_uses_the_current_opening_and_discards_a_late_verdict() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path));
        let (mut peer, updates, host, _answers, worker) =
            connect(&mut follower, &listener, BoardTarget::Explicit(BOARD.into())).await;
        peer.subscribe_host().await;
        peer.expect_get().await;
        let snapshot = |revision| json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": revision, "opening": "first",
            "objects": [{"id": "obj_source", "type": "code", "rev": revision, "z": 0,
                "frame": {"x": revision * 100, "y": 0, "w": 300, "h": 200},
                "props": {"path": "justfile"}}]
        }});
        peer.send(snapshot(1)).await;
        let epoch = next_scene(&updates).await.epoch;
        host.validate_code_location(epoch, 1, "/fixture/justfile".into(), Some(2..=2), false).unwrap();
        let id = peer.expect_lifecycle("code.validate_location",
            json!({"board": BOARD, "opening": "first", "path": "/fixture/justfile", "line": 2}),
        ).await;
        peer.send(json!({"id": id, "ok": true, "result": {"path": "/canonical/justfile"}})).await;
        let legacy = code_verdict(&updates, epoch, 1).await.unwrap();
        assert_eq!(legacy.path, "/canonical/justfile");
        assert!(legacy.matches.is_none(), "a path-only reply cannot authorize creating a tile");

        host.validate_code_location(epoch, 2, "justfile".into(), Some(2..=2), false).unwrap();
        let id = peer.expect_lifecycle("code.validate_location",
            json!({"board": BOARD, "opening": "first", "path": "justfile", "line": 2}),
        ).await;
        peer.send(json!({"id": id, "ok": true, "result": {
            "path": "/canonical/justfile", "matches": {"obj_source": 2},
        }})).await;
        let checked = code_verdict(&updates, epoch, 2).await.unwrap();
        assert_eq!(checked.path, "/canonical/justfile");
        assert_eq!(checked.matches.unwrap().get("obj_source"), Some(&2));

        host.validate_code_location(epoch, 3, "justfile".into(), Some(2..=2), true).unwrap();
        peer.expect_get().await;
        peer.send(snapshot(2)).await;
        let refreshed = next_scene(&updates).await;
        assert_eq!(refreshed.object("obj_source").unwrap().rev, 2);
        let params = json!({"board": BOARD, "opening": "first", "path": "justfile", "line": 2});
        let id = peer.expect_lifecycle("code.validate_location", params.clone()).await;
        peer.send(json!({"id": id, "ok": true, "result": {
            "path": "/canonical/justfile", "matches": {"obj_source": 2},
        }})).await;
        let checked = code_verdict(&updates, epoch, 3).await.unwrap();
        assert_eq!(checked.matches.unwrap().get("obj_source"), Some(&2));

        host.validate_code_location(epoch, 4, "other.rs".into(), Some(2..=2), false).unwrap();
        let id = peer.expect_lifecycle(
            "code.validate_location",
            json!({"board": BOARD, "opening": "first", "path": "other.rs", "line": 2}),
        ).await;
        peer.send(json!({"id": id, "ok": true, "result": {
            "path": "/canonical/other.rs", "matches": {},
        }})).await;
        let checked = code_verdict(&updates, epoch, 4).await.unwrap();
        assert!(checked.matches.is_some_and(|matches| matches.is_empty()));

        for (request, range, params) in [
            (7, None, json!({"board": BOARD, "opening": "first", "path": "justfile"})),
            (8, Some(2..=4), json!({"board": BOARD, "opening": "first", "path": "justfile", "line": 2, "endLine": 4})),
        ] {
            host.validate_code_location(epoch, request, "justfile".into(), range, false).unwrap();
            let id = peer.expect_lifecycle("code.validate_location", params).await;
            peer.send(json!({"id": id, "ok": true, "result": {"path": "/canonical/justfile", "matches": {}}})).await;
            assert_eq!(code_verdict(&updates, epoch, request).await.unwrap().path, "/canonical/justfile");
        }

        host.validate_code_location(epoch, 5, "justfile".into(), Some(2..=2), false).unwrap();
        let id = peer.expect_lifecycle("code.validate_location", params).await;
        peer.event("board.closed", BOARD).await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        peer.send(json!({"id": id, "ok": true, "result": {
            "path": "/canonical/justfile", "matches": {"obj_source": 3},
        }})).await;
        assert!(matches!(code_verdict(&updates, epoch, 5).await, Err(TransportError::Unsent)));
        host.validate_code_location(epoch, 6, "justfile".into(), Some(2..=2), true).unwrap();
        assert!(matches!(code_verdict(&updates, epoch, 6).await, Err(TransportError::Unsent)));
        drop(updates);
        worker.await;
    });
}

#[test]
fn seen_uses_the_exact_marker_and_keeps_the_hosts_answer_after_refusal() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path));
        let (mut peer, updates, host, _answers, worker) = connect(
            &mut follower,
            &listener,
            BoardTarget::Listed(open_board(BOARD, "Live", None, None)),
        )
        .await;
        peer.subscribe_host().await;
        peer.expect_get().await;
        attention_snapshot(&mut peer, Some(FIRST_RAISE)).await;
        let mut scene = next_scene(&updates).await;

        for (stamp, result, current, refused) in [
            (
                FIRST_RAISE,
                json!({"ok": true, "result": {"cleared": false, "seen": false}}),
                Some(SECOND_RAISE),
                true,
            ),
            (
                SECOND_RAISE,
                json!({"ok": false, "error": {"code": "too_large", "message": "refused"}}),
                Some(SECOND_RAISE),
                true,
            ),
            (
                SECOND_RAISE,
                json!({"ok": true, "result": {"cleared": true, "seen": false}}),
                None,
                false,
            ),
        ] {
            let entry = Seen {
                attempt: 1,
                id: "obj_marked".into(),
                rev: None,
                marker: Some(scene.marker("obj_marked").unwrap().raised_at.clone()),
            };
            let epoch = scene.epoch;
            let submitting = host.clone();
            let requested = entry.clone();
            let outcome = smol::spawn(async move { submitting.seen(epoch, vec![requested]).await });
            let mut reply = result;
            reply["id"] = peer.expect_lifecycle("view.seen", json!({
                "id": "obj_marked", "board": BOARD, "opening": "attention",
                "marker": {"id": "obj_marked", "raisedAt": stamp}
            })).await;
            peer.send(reply).await;
            let report = outcome.await;
            assert!(!report.unsupported);
            assert_eq!(report.refused, if refused { vec![entry] } else { vec![] });
            peer.expect_get().await;
            attention_snapshot(&mut peer, current).await;
            scene = next_scene(&updates).await;
            assert_eq!(
                scene.marker("obj_marked").map(|marker| marker.raised_at.as_str()),
                current,
            );
        }

        drop(updates);
        worker.await;
    });
}

async fn terminal_snapshot(peer: &mut Peer, board: &str, rev: u64, opening: &str, stamp: Option<&str>) {
    let mut result = json!({
        "board": board, "root": "/fixture", "revision": rev, "opening": opening,
        "objects": [
            {"id": "obj_agent", "type": "terminal", "rev": rev, "z": 1,
             "frame": {"x": 0, "y": 0, "w": 460, "h": 244},
             "props": {"lifecycle": {"state": "done"}}},
            {"id": "obj_already_seen", "type": "terminal", "rev": rev, "z": 2,
             "frame": {"x": 500, "y": 0, "w": 460, "h": 244},
             "props": {"lifecycle": {"state": "done", "seen": true}}}
        ]
    });
    if let Some(stamp) = stamp {
        result["attention"] = json!([{"id": "obj_agent", "raisedAt": stamp}]);
    }
    peer.send(json!({"id": GET_ID, "ok": true, "result": result})).await;
}

#[test]
fn seen_does_not_send_the_rest_of_a_batch_to_a_reopened_or_switched_board() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path));
        let (mut peer, updates, host, _answers, worker) =
            connect(&mut follower, &listener, BoardTarget::Explicit(BOARD.into())).await;
        peer.subscribe_host().await;
        peer.expect_get().await;
        terminal_snapshot(&mut peer, BOARD, 7, "first", None).await;
        let scene = next_scene(&updates).await;
        let terminal = scene.terminal("obj_agent").unwrap();
        assert!(terminal.terminal_needs_seen());
        assert!(!scene.terminal("obj_already_seen").unwrap().terminal_needs_seen());
        let rev = terminal.rev;
        let seen = || Seen { attempt: 1, id: "obj_agent".into(), rev: Some(rev), marker: None };
        let entries = vec![seen(), seen()];
        let submitting = host.clone();
        let epoch = scene.epoch;
        let outcome = smol::spawn(async move { submitting.seen(epoch, entries).await });
        let id = peer.expect_lifecycle("view.seen", json!({
            "id": "obj_agent", "board": BOARD, "opening": "first", "rev": 7
        })).await;

        peer.event("board.closed", BOARD).await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        peer.event("board.opened", BOARD).await;
        peer.send(json!({"id": id, "ok": true, "result": {"cleared": false, "seen": true}})).await;
        peer.expect_get().await;
        terminal_snapshot(&mut peer, BOARD, 7, "second", None).await;
        let reopened = next_scene(&updates).await;
        assert_eq!(outcome.await.refused, vec![seen(), seen()]);
        assert!(reopened.terminal("obj_agent").unwrap().terminal_needs_seen());
        assert_eq!(host.seen(epoch, vec![seen()]).await.refused, vec![seen()]);

        let _answers = host.switch(open_board(OTHER, "Other", None, None)).unwrap();
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Selected(Some(board))
            if board.id == OTHER));
        peer.expect_get_of(OTHER).await;
        terminal_snapshot(&mut peer, OTHER, 7, "other", None).await;
        let switched = next_scene(&updates).await;
        assert_eq!(host.seen(reopened.epoch, vec![seen()]).await.refused, vec![seen()]);
        assert!(switched.terminal("obj_agent").unwrap().terminal_needs_seen());

        let epoch = switched.epoch;
        let entry = seen();
        let outcome = smol::spawn(async move { host.seen(epoch, vec![entry]).await });
        let id = peer.expect_lifecycle("view.seen", json!({
            "id": "obj_agent", "board": OTHER, "opening": "other", "rev": 7
        })).await;
        peer.send(json!({"id": id, "ok": true, "result": {
            "cleared": false, "seen": true,
            "object": {"id": "obj_agent", "type": "terminal", "rev": 8, "z": 1,
                       "frame": {"x": 0, "y": 0, "w": 460, "h": 244},
                       "props": {"lifecycle": {"state": "idle", "seen": true}}}
        }})).await;
        assert!(outcome.await.refused.is_empty());
        peer.expect_get_of(OTHER).await;
        terminal_snapshot(&mut peer, OTHER, 9, "other", None).await;
        let authoritative = next_scene(&updates).await;
        let terminal = authoritative.terminal("obj_agent").unwrap();
        assert_eq!(terminal.rev, 9);
        assert!(terminal.terminal_needs_seen());

        drop(updates);
        worker.await;
    });
}

#[test]
fn seen_reports_reopened_board_and_partial_acknowledgments_as_refused() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path));
        let (mut peer, updates, host, _answers, worker) =
            connect(&mut follower, &listener, BoardTarget::Explicit(BOARD.into())).await;
        peer.subscribe_host().await;
        peer.expect_get().await;
        terminal_snapshot(&mut peer, BOARD, 7, "first", Some(FIRST_RAISE)).await;
        let scene = next_scene(&updates).await;
        let entry = Seen {
            attempt: 1,
            id: "obj_agent".into(),
            rev: Some(scene.terminal("obj_agent").unwrap().rev),
            marker: Some(scene.marker("obj_agent").unwrap().raised_at.clone()),
        };

        let submitting = host.clone();
        let requested = entry.clone();
        let epoch = scene.epoch;
        let outcome = smol::spawn(async move { submitting.seen(epoch, vec![requested]).await });
        let id = peer.expect_lifecycle("view.seen", json!({
            "id": "obj_agent", "board": BOARD, "opening": "first", "rev": 7,
            "marker": {"id": "obj_agent", "raisedAt": FIRST_RAISE}
        })).await;
        // The host reopened before dispatch. No lifecycle event has reached the follower.
        peer.send(json!({"id": id, "ok": false, "error": {
            "code": "conflict", "message": "board has reopened"
        }})).await;
        let report = outcome.await;
        assert_eq!(report.refused, vec![entry.clone()]);
        assert!(!report.unsupported, "a stale scoped attempt is not a legacy-host response");
        peer.expect_get().await;
        terminal_snapshot(&mut peer, BOARD, 7, "second", Some(FIRST_RAISE)).await;
        let reopened = next_scene(&updates).await;
        assert!(reopened.terminal("obj_agent").unwrap().terminal_needs_seen());

        let requested = entry.clone();
        let outcome = smol::spawn(async move { host.seen(reopened.epoch, vec![requested]).await });
        let id = peer.expect_lifecycle("view.seen", json!({
            "id": "obj_agent", "board": BOARD, "opening": "second", "rev": 7,
            "marker": {"id": "obj_agent", "raisedAt": FIRST_RAISE}
        })).await;
        peer.send(json!({"id": id, "ok": true, "result": {"cleared": false, "seen": true}})).await;
        assert_eq!(outcome.await.refused, vec![entry]);
        peer.expect_get().await;
        terminal_snapshot(&mut peer, BOARD, 8, "second", Some(SECOND_RAISE)).await;
        let authoritative = next_scene(&updates).await;
        assert_eq!(authoritative.marker("obj_agent").unwrap().raised_at, SECOND_RAISE);

        drop(updates);
        worker.await;
    });
}

#[test]
fn seen_uses_guarded_legacy_params_on_mac_but_not_on_a_base_daemon() {
    for opening in [None, Some("base")] {
        let (_dir, path, listener) = listen();
        within_deadline(async {
            let mut follower = Follower::new(Link::Socket(path));
            let (mut peer, updates, host, _answers, worker) =
                connect(&mut follower, &listener, BoardTarget::Explicit(BOARD.into())).await;
            peer.subscribe_host().await;
            peer.expect_get().await;
            let mut result = json!({
                "board": BOARD, "root": "/fixture", "revision": 7,
                "objects": [{"id": "obj_agent", "type": "terminal", "rev": 7, "z": 0,
                    "frame": {"x": 0, "y": 0, "w": 460, "h": 244},
                    "props": {"lifecycle": {"state": "done"}}}],
                "attention": [{"id": "obj_agent", "raisedAt": FIRST_RAISE}]
            });
            if let Some(opening) = opening {
                result["opening"] = json!(opening);
            }
            peer.send(json!({"id": GET_ID, "ok": true, "result": result})).await;
            let scene = next_scene(&updates).await;
            let entry = Seen { attempt: 1, id: "obj_agent".into(), rev: Some(7), marker: Some(FIRST_RAISE.into()) };
            let epoch = scene.epoch;
            let submitting = host.clone();
            let requested = entry.clone();
            let outcome = smol::spawn(async move { submitting.seen(epoch, vec![requested]).await });
            let mut params = json!({
                "id": "obj_agent", "rev": 7,
                "marker": {"id": "obj_agent", "raisedAt": FIRST_RAISE}
            });
            if let Some(opening) = opening {
                params["board"] = json!(BOARD);
                params["opening"] = json!(opening);
            }
            let id = peer.expect_lifecycle("view.seen", params).await;
            if opening.is_some() {
                peer.send(json!({"id": id, "ok": false, "error": {
                    "code": "invalid_params", "message": "unknown params board, opening; view.seen takes id (required), rev, marker"
                }})).await;
                let refused = outcome.await;
                assert!(refused.unsupported);
                assert_eq!(refused.refused, vec![entry.clone()]);
                let retry = host.seen(epoch, vec![entry.clone()]).await;
                assert!(retry.unsupported);
                assert_eq!(retry.refused, vec![entry]);
                // A pending bare acknowledgment would arrive before this read.
                let list = smol::spawn(async move { host.list().await.unwrap() });
                peer.list(json!([])).await;
                assert!(list.await.is_empty());
            } else {
                peer.send(json!({"id": id, "ok": true, "result": {"cleared": true, "seen": true}})).await;
                let report = outcome.await;
                assert!(!report.unsupported);
                assert!(report.refused.is_empty());
                peer.expect_get().await;
                result["attention"] = json!([]);
                peer.send(json!({"id": GET_ID, "ok": true, "result": result})).await;
                assert!(next_scene(&updates).await.attention().is_empty());
            }
            drop(updates);
            worker.await;
        });
    }
}

/// A host with no open board: the link follows none, and reads nothing for any board's events,
/// until the switcher picks one. A refused listing, the switcher's or the one as the link starts,
/// says so and leaves the link up.
#[test]
fn no_open_board_follows_none_and_a_refused_listing_leaves_the_link_up() {
    let refusal = |id: Value| json!({"id": id, "ok": false, "error": {"code": "unavailable", "message": "busy"}});
    let refused = |error: &TransportError| matches!(error, TransportError::Server { code, .. } if code == "unavailable");
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path.clone()));
        let (mut peer, updates, host, _answers, worker) =
            connect(&mut follower, &listener, BoardTarget::Discover).await;
        peer.subscribe_host().await;
        peer.list(json!([{"board": BOARD, "root": "/work/live", "open": false}]))
            .await;
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(None)
        ));
        peer.event("board.opened", BOARD).await;
        peer.event("object.updated", BOARD).await;
        peer.expect_quiet().await;

        let listed = smol::spawn({
            let host = host.clone();
            async move { host.list().await }
        });
        let id = peer.expect_list().await;
        peer.send(refusal(id)).await;
        assert!(refused(&listed.await.unwrap_err()));
        let _answers = host.switch(open_boards()[0].clone()).unwrap();
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(Some(board)) if board.id == BOARD
        ));
        peer.expect_get().await;
        peer.snapshot(BOARD, 2, false).await;
        assert_eq!(next_scene(&updates).await.revision, 2);
        drop(updates);
        worker.await;

        let (mut peer, updates, host, _answers, worker) =
            connect(&mut follower, &listener, BoardTarget::Discover).await;
        peer.subscribe_host().await;
        let id = peer.expect_list().await;
        peer.send(refusal(id)).await;
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::DiscoveryFailed(error) if refused(&error)
        ));
        let listed = smol::spawn({
            let host = host.clone();
            async move { host.list().await }
        });
        peer.list(listing()).await;
        assert_eq!(listed.await.unwrap(), open_boards());
        drop(updates);
        worker.await;
    });
}

/// The switcher also lists the boards the host says are closed, with the host's own root for each,
/// the most recently saved first. An entry that does not say it is not open, is archived, another
/// host's, or has no root is not one of them.
#[test]
fn the_host_lists_its_closed_boards_for_the_switcher() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path));
        let (mut peer, updates, host, _answers, worker) =
            connect(&mut follower, &listener, BoardTarget::HostOnly).await;
        peer.subscribe_host().await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Selected(None)));

        let listed = smol::spawn({
            let host = host.clone();
            async move { host.boards().await }
        });
        peer.list(json!([
            {"board": "brd_never", "root": "~/never saved", "open": false, "updatedAt": 5},
            {"board": "brd_old", "root": "/work/old/", "open": false, "objects": 2,
             "updatedAt": "2026-01-01T00:00:00Z"},
            {"board": "brd_unsaid", "root": "/unsaid"},
            {"board": "brd_archived", "root": "/gone", "open": false, "archived": true},
            {"board": "brd_remote", "root": "/remote", "open": false, "remote": true},
            {"board": "brd_rootless", "open": false},
            {"board": "brd_blank", "root": "", "open": false},
            {"board": "brd_new", "root": "/work/new", "title": "New", "open": false,
             "updatedAt": "2026-12-01T00:00:00Z"},
            {"board": BOARD, "root": "/work/live", "open": true},
        ]))
        .await;
        let closed = |id: &str, title: &str, root: &str, objects| ClosedBoard {
            id: id.into(),
            title: title.into(),
            root: root.into(),
            objects,
        };
        assert_eq!(
            listed.await.unwrap(),
            HostBoards {
                open: vec![open_board(BOARD, "live", Some("/work/live"), None)],
                closed: vec![
                    closed("brd_new", "New", "/work/new", None),
                    closed("brd_old", "old", "/work/old/", Some(2)),
                    closed("brd_never", "never saved", "~/never saved", None),
                ],
            }
        );
        drop(updates);
        worker.await;
    });
}

/// A switch reads the board picked, on the link's one subscription. The board it left is read no
/// more, however its events come, and the switch starts another epoch. Only a switch is announced:
/// neither the board named at launch nor one picked from a listing as the link starts is.
#[test]
fn a_switch_reads_the_board_picked_on_the_links_one_subscription() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path.clone()));
        let (mut peer, updates, host, _answers, worker) = connect(
            &mut follower,
            &listener,
            BoardTarget::Explicit(BOARD.into()),
        )
        .await;
        peer.subscribe_host().await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 5, false).await;
        let first = next_scene(&updates).await;
        let _answers = host.switch(open_board(OTHER, "Other", None, None)).unwrap();
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(Some(board)) if board.id == OTHER
        ));
        peer.expect_get_of(OTHER).await;
        peer.event("object.updated", BOARD).await;
        peer.snapshot(OTHER, 2, false).await;
        let second = next_scene(&updates).await;
        assert_eq!((second.board.as_str(), second.revision), (OTHER, 2));
        assert!(second.epoch > first.epoch);
        peer.event("board.closed", BOARD).await;
        peer.expect_quiet().await;
        assert!(
            updates.is_empty(),
            "the board left still reached the viewer"
        );
        peer.event("object.created", OTHER).await;
        peer.expect_get_of(OTHER).await;
        peer.snapshot(OTHER, 3, false).await;
        assert_eq!(next_scene(&updates).await.revision, 3);
        drop(updates);
        worker.await;

        let (mut peer, updates, _host, _answers, worker) = connect(
            &mut follower,
            &listener,
            BoardTarget::Listed(open_board(OTHER, "Other", None, None)),
        )
        .await;
        peer.subscribe_host().await;
        peer.expect_get_of(OTHER).await;
        peer.snapshot(OTHER, 3, false).await;
        assert_eq!(next_scene(&updates).await.board, OTHER);
        drop(updates);
        worker.await;
    });
}

/// A board listed open can close before the link reads it. Its closed snapshot never shows, and
/// the link writes nothing to open it again: it waits for the host to. From easld, the close's
/// event comes first, and the read is refused.
#[test]
fn a_board_closed_since_it_was_listed_shows_nothing_until_it_opens() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path.clone()));
        let (mut peer, updates, host, _answers, worker) =
            connect(&mut follower, &listener, BoardTarget::Discover).await;
        peer.subscribe_host().await;
        peer.list(listing()).await;
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(Some(_))
        ));
        peer.expect_get().await;
        peer.snapshot(BOARD, 9, true).await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        peer.event("object.updated", BOARD).await;
        peer.expect_quiet().await;
        peer.event("board.opened", BOARD).await;
        peer.expect_get().await;
        peer.snapshot(BOARD, 1, false).await;
        assert!(!next_scene(&updates).await.closed);

        let _answers = host.switch(open_board(OTHER, "Other", None, None)).unwrap();
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(Some(_))
        ));
        peer.expect_get_of(OTHER).await;
        peer.event("board.closed", OTHER).await;
        peer.reject_get("not_found").await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        peer.expect_quiet().await;
        assert!(updates.is_empty());
        drop(updates);
        worker.await;
    });
}

/// A switch waits for the answer on the wire, which goes to the board it was composed on, and
/// leaves every other answer to that board unsent: the one queued behind it, a later one, and one
/// composed on it but sent with the new board's answers, even to an ask of the same ID and
/// revision.
#[test]
fn a_switch_lets_the_answer_on_the_wire_finish_and_unsends_the_rest() {
    let snapshot = |board: &str, opening: &str| {
        json!({"id": GET_ID, "ok": true, "result": {
            "board": board, "root": "/fixture", "revision": 5, "opening": opening,
            "objects": [ask("obj_a", 3, "open")]
        }})
    };
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path.clone()));
        let (mut peer, updates, host, answers, worker) = connect(
            &mut follower,
            &listener,
            BoardTarget::Explicit(BOARD.into()),
        )
        .await;
        peer.subscribe_host().await;
        peer.expect_get().await;
        peer.send(snapshot(BOARD, "first")).await;
        let left = next_scene(&updates).await.epoch;
        let sent = smol::spawn({
            let answers = answers.clone();
            async move { answers.submit(pick("now"), step()).await }
        });
        let request = peer.expect_answer().await;
        assert_eq!(
            (&request["params"]["board"], &request["params"]["opening"]),
            (&json!(BOARD), &json!("first"))
        );
        let mut queued = Box::pin(answers.submit(pick("later"), step()));
        assert!(future::poll_once(&mut queued).await.is_none());
        let switched = host.switch(open_board(OTHER, "Other", None, None)).unwrap();
        peer.answered("obj_a", 4).await;
        assert_eq!(sent.await.unwrap().rev, 4);
        assert!(matches!(queued.await, Err(TransportError::Unsent)));
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(Some(board)) if board.id == OTHER
        ));
        assert!(matches!(
            answers.submit(pick("now"), step()).await,
            Err(TransportError::Unsent)
        ));

        peer.expect_get_of(OTHER).await;
        peer.send(snapshot(OTHER, "second")).await;
        let epoch = next_scene(&updates).await.epoch;
        assert!(epoch > left);
        assert!(matches!(
            switched
                .submit(Answer {
                    epoch: left,
                    ..pick("now")
                }, step())
                .await,
            Err(TransportError::Unsent)
        ));
        peer.expect_quiet().await;
        let again = smol::spawn(async move {
            switched
                .submit(Answer {
                    epoch,
                    ..pick("later")
                }, step())
                .await
        });
        let request = peer.expect_answer().await;
        assert_eq!(
            (&request["params"]["board"], &request["params"]["opening"]),
            (&json!(OTHER), &json!("second"))
        );
        peer.answered("obj_a", 4).await;
        again.await.unwrap();
        drop(updates);
        worker.await;
    });
}

/// A host that does not name its openings of a board (the Mac app) takes no board with an answer
/// either: one to a board picked from its listing never goes, as nothing keeps it to that board.
#[test]
fn an_answer_to_a_listed_board_never_goes_without_the_hosts_opening() {
    let (_dir, path, listener) = listen();
    within_deadline(async {
        let mut follower = Follower::new(Link::Socket(path.clone()));
        let (mut peer, updates, _host, answers, worker) = connect(
            &mut follower,
            &listener,
            BoardTarget::Listed(open_boards()[0].clone()),
        )
        .await;
        peer.subscribe_host().await;
        peer.expect_get().await;
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": 5, "objects": [ask("obj_a", 3, "open")]
        }}))
        .await;
        let epoch = next_scene(&updates).await.epoch;
        assert!(matches!(
            answers
                .submit(Answer {
                    epoch,
                    ..pick("now")
                }, step())
                .await,
            Err(TransportError::Unscoped)
        ));
        peer.expect_quiet().await;
        drop(updates);
        worker.await;
    });
}

#[cfg(feature = "viewer")]
mod previews {
    use super::*;
    use easl_desktop::{
        ChangesRequest, CodePreview, PreviewError, Relay, changes_preview, image_preview, note_preview,
    };
    use gpui::RenderImage;
    use image::{
        ExtendedColorType, ImageEncoder, Rgb, RgbImage, Rgba, RgbaImage,
        codecs::{
            jpeg::JpegEncoder,
            png::{CompressionType, FilterType, PngEncoder},
        },
    };
    use std::{
        env,
        fs::File,
        future::pending,
        process::{Child, Command, Stdio},
        sync::Arc,
        thread,
    };

    const MAX_PIXELS: u32 = 128;
    const PNG_LIMIT: usize = 4 * 1024 * 1024;
    const BASE64_LIMIT: usize = PNG_LIMIT.div_ceil(3) * 4;
    const ENVELOPE_LIMIT: usize = 16 * 1024;
    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const CLEAR: [u8; 4] = [0; 4];
    const HALF_GREEN: [u8; 4] = [0, 255, 0, 128];

    struct Daemon {
        child: Child,
        dir: SocketDir,
        socket: PathBuf,
    }

    impl Daemon {
        fn start() -> Self {
            let tmp = Path::new("/data/tmp");
            let dir = if tmp.is_dir() {
                SocketDir::under(tmp)
            } else {
                SocketDir::private()
            };
            let binary = match env::var_os("EASL_TEST_EASLD") {
                Some(path) => fs::canonicalize(path).expect("locate EASL_TEST_EASLD"),
                None => {
                    let binary = dir.0.join("easld");
                    let build = Command::new("go")
                        .arg("-C")
                        .arg("../../easld")
                        .args(["build", "-p", "4", "-o"])
                        .arg(&binary)
                        .arg("./cmd/easld")
                        .env("GOTMPDIR", &dir.0)
                        .output()
                        .expect("build easld with Go or set EASL_TEST_EASLD");
                    assert!(
                        build.status.success(),
                        "easld build failed: {}",
                        String::from_utf8_lossy(&build.stderr),
                    );
                    binary
                }
            };
            let home = dir.0.join("home");
            let socket = dir.0.join("daemon.sock");
            let log = dir.0.join("daemon.log");
            let child = Command::new(binary)
                .arg("--home")
                .arg(&home)
                .arg("--socket")
                .arg(&socket)
                .arg("--own-terminals=false")
                .arg("--zmx")
                .arg(home.join("disabled-zmx"))
                .current_dir(&dir.0)
                .env_clear()
                .env("HOME", &home)
                // Changes previews run git.
                .env("PATH", env::var_os("PATH").unwrap_or_default())
                .env("TMPDIR", &dir.0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(File::create(&log).unwrap())
                .spawn()
                .expect("spawn private easld");
            let mut daemon = Self { child, dir, socket };
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                assert!(
                    daemon.child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                    "easld did not start: {}",
                    fs::read_to_string(&log).unwrap(),
                );
                if std::os::unix::net::UnixStream::connect(&daemon.socket).is_ok() {
                    return daemon;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }

        async fn request(&self, method: &str, params: Value) -> Value {
            let stream = UnixStream::connect(&self.socket).await.unwrap();
            let mut peer = Peer(BufReader::new(stream));
            peer.send(json!({"id": method, "method": method, "params": params}))
                .await;
            let reply = peer.read().await;
            assert_eq!(reply["id"], method);
            reply
        }

        async fn rpc(&self, method: &str, params: Value) -> Value {
            let mut reply = self.request(method, params).await;
            assert_eq!(reply["ok"], true, "{method}: {reply}");
            reply.get_mut("result").unwrap().take()
        }

        async fn add_image(&self, board: &str, path: &str) -> Value {
            self.rpc(
                "object.create",
                json!({"board": board, "type": "image", "props": {"path": path},
                    "frame": {"x": 0, "y": 0, "w": 200, "h": 100}, "overlap": "allow"}),
            )
            .await
            .get_mut("object")
            .unwrap()
            .take()
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    mod stacking {
        use super::*;
        use easl_desktop::{Edit, EditAction, EditOutcome, LatestChange};

        const VIEWER: &str = "vw_stacking";

        fn send(host: &Host, epoch: u64, step: u64, action: EditAction) {
            host.edit(Edit { epoch, viewer: VIEWER.into(), step, action }).unwrap();
        }

        async fn verdict(updates: &Receiver<BoardUpdate>, expected_epoch: u64) -> Result<EditOutcome, TransportError> {
            loop {
                match updates.recv().await.unwrap() {
                    BoardUpdate::Edited { epoch, result } => {
                        assert_eq!(epoch, expected_epoch);
                        return result;
                    }
                    BoardUpdate::Sample(_) | BoardUpdate::ComposerReceipts(_) => {}
                    other => panic!("expected an edit verdict, got {other:?}"),
                }
            }
        }

        async fn stack(peer: &mut Peer, id: &str, rev: u64, z: i64) -> Value {
            let request = peer.read().await;
            assert_eq!(request["method"], "object.update");
            assert_eq!(request["params"], json!({
                "board": BOARD, "opening": "opening", "viewer": VIEWER, "step": 1,
                "id": id, "rev": rev, "z": z,
            }));
            request["id"].clone()
        }

        #[test]
        fn disconnect_reports_confirmed_layers_before_the_link_ends() {
            let (_dir, socket, listener) = listen();
            within_deadline(async {
                let mut follower = Follower::new(Link::Socket(socket));
                let (updates, host, _, worker) = follower.connect(BoardTarget::Explicit(BOARD.into()));
                let worker = smol::spawn(worker);
                let mut peer = Peer(BufReader::new(listener.accept().await.unwrap().0));
                peer.subscribe_host().await;
                peer.expect_get().await;
                peer.send(json!({"id": GET_ID, "ok": true, "result": {
                    "board": BOARD, "root": "/fixture", "opening": "opening", "revision": 7, "objects": [],
                }})).await;
                let epoch = next_scene(&updates).await.epoch;
                send(&host, epoch, 1, EditAction::Restack(vec![("obj_a".into(), 3, 20), ("obj_b".into(), 4, 21)]));
                let id = stack(&mut peer, "obj_a", 3, 20).await;
                peer.send(json!({"id": id, "ok": true, "result": {
                    "object": {"id": "obj_a", "rev": 4, "z": 20},
                }})).await;
                stack(&mut peer, "obj_b", 4, 21).await;
                drop(peer);
                assert!(matches!(verdict(&updates, epoch).await,
                    Err(TransportError::PartialRestack { source, disconnected: true })
                        if matches!(source.as_ref(), TransportError::Unconfirmed)));
                assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Ended(_)));
                worker.await;
            });
        }

        #[test]
        fn stacking_never_falls_back_to_an_unscoped_write() {
            for opening in [None, Some("opening")] {
                let (_dir, socket, listener) = listen();
                within_deadline(async {
                    let mut follower = Follower::new(Link::Socket(socket));
                    let (updates, host, _, worker) = follower.connect(BoardTarget::Explicit(BOARD.into()));
                    let worker = smol::spawn(worker);
                    let mut peer = Peer(BufReader::new(listener.accept().await.unwrap().0));
                    peer.subscribe_host().await;
                    peer.expect_get().await;
                    peer.send(json!({"id": GET_ID, "ok": true, "result": {
                        "board": BOARD, "root": "/fixture", "opening": opening, "revision": 7, "objects": [],
                    }})).await;
                    let epoch = next_scene(&updates).await.epoch;
                    send(&host, epoch, 1, EditAction::Restack(vec![("obj_a".into(), 3, 20)]));
                    if opening.is_some() {
                        let id = stack(&mut peer, "obj_a", 3, 20).await;
                        peer.send(json!({"id": id, "ok": false, "error": {
                            "code": "invalid_params", "message": "unknown params board, opening",
                        }})).await;
                        assert!(matches!(verdict(&updates, epoch).await,
                            Err(TransportError::Server { code, .. }) if code == "invalid_params"));
                    } else {
                        assert!(matches!(verdict(&updates, epoch).await, Err(TransportError::Unscoped)));
                    }
                    peer.expect_quiet().await;
                    drop(updates);
                    worker.await;
                });
            }
        }

        async fn layers(daemon: &Daemon, board: &str, ids: &[String; 3]) -> [(u64, i64); 3] {
            let snapshot = daemon.rpc("board.get", json!({"board": board})).await;
            let objects = snapshot["objects"].as_array().unwrap();
            std::array::from_fn(|i| {
                let object = objects.iter().find(|object| object["id"] == ids[i]).unwrap();
                (object["rev"].as_u64().unwrap(), object["z"].as_i64().unwrap())
            })
        }

        #[test]
        fn real_daemon_stacking_groups_writes_and_keeps_the_safe_subset_on_undo_redo() {
            let daemon = Daemon::start();
            let root = daemon.dir.0.join("stacking");
            fs::create_dir(&root).unwrap();
            within_deadline(async {
                let board = daemon.rpc("board.open", json!({"root": root})).await;
                let board = board["board"].as_str().unwrap();
                let mut ids = [String::new(), String::new(), String::new()];
                for (i, id) in ids.iter_mut().enumerate() {
                    let created = daemon.rpc("object.create", json!({
                        "board": board, "type": "note", "props": {"markdown": "Stack"},
                        "frame": {"x": i * 200, "y": 0, "w": 160, "h": 80},
                    })).await;
                    *id = created["object"]["id"].as_str().unwrap().to_owned();
                    daemon.rpc("object.update", json!({"board": board, "id": id, "z": i + 1})).await;
                }
                let mut follower = Follower::new(Link::Socket(daemon.socket.clone()));
                let (updates, host, _, worker) = follower.connect(BoardTarget::Explicit(board.into()));
                let worker = smol::spawn(worker);
                let epoch = next_scene(&updates).await.epoch;
                let observed = layers(&daemon, board, &ids).await;
                send(&host, epoch, 1, EditAction::Restack(vec![
                    (ids[0].clone(), observed[0].0, 4),
                    (ids[1].clone(), observed[1].0, 5),
                ]));
                assert_eq!(verdict(&updates, epoch).await.unwrap(), EditOutcome::Restacked { disconnected: false });
                assert_eq!(layers(&daemon, board, &ids).await.map(|(_, z)| z), [4, 5, 3]);

                for (action, zs) in [(EditAction::Undo, [1, 2, 3]), (EditAction::Redo, [4, 5, 3])] {
                    send(&host, epoch, 1, action);
                    assert!(matches!(verdict(&updates, epoch).await.unwrap(),
                        EditOutcome::Replayed { step: Some(1), pushed: true, kept: false, .. }));
                    assert_eq!(layers(&daemon, board, &ids).await.map(|(_, z)| z), zs);
                }

                daemon.rpc("object.update", json!({"board": board, "id": ids[0], "z": 8})).await;
                send(&host, epoch, 1, EditAction::Undo);
                assert!(matches!(verdict(&updates, epoch).await.unwrap(),
                    EditOutcome::Replayed { step: Some(1), pushed: true, kept: true, .. }));
                assert_eq!(layers(&daemon, board, &ids).await.map(|(_, z)| z), [8, 2, 3]);

                let observed = layers(&daemon, board, &ids).await;
                daemon.rpc("object.update", json!({"board": board, "id": ids[1], "props": {"title": "Newer"}})).await;
                send(&host, epoch, 2, EditAction::Restack((0..3)
                    .map(|i| (ids[i].clone(), observed[i].0, 10 + i as i64))
                    .collect()));
                assert!(matches!(verdict(&updates, epoch).await,
                    Err(TransportError::PartialRestack { source, disconnected: false })
                        if matches!(source.as_ref(), TransportError::Server { code, .. } if code == "conflict")));
                assert_eq!(layers(&daemon, board, &ids).await.map(|(_, z)| z), [10, 2, 3]);
                for (action, zs) in [(EditAction::Undo, [8, 2, 3]), (EditAction::Redo, [10, 2, 3])] {
                    send(&host, epoch, 2, action);
                    assert!(matches!(verdict(&updates, epoch).await.unwrap(),
                        EditOutcome::Replayed { step: Some(2), pushed: true, kept: false, .. }));
                    assert_eq!(layers(&daemon, board, &ids).await.map(|(_, z)| z), zs);
                }

                // The board's own history has what others did too: a note's title, then the restack,
                // then the undo and redo of that as this window's changes.
                daemon.rpc("object.update", json!({"board": board, "id": ids[2], "z": 30})).await;
                for (redo, zs) in [(false, [10, 2, 3]), (false, [8, 2, 3]), (true, [10, 2, 3]), (true, [10, 2, 30])] {
                    send(&host, epoch, 3, EditAction::Latest(LatestChange { redo, ..Default::default() }));
                    let EditOutcome::Latest(Some(replay)) = verdict(&updates, epoch).await.unwrap() else { panic!("nothing to replay") };
                    assert_eq!((replay.did.as_str(), replay.by, replay.kept), ("restacked a note", None, 0));
                    assert_eq!(layers(&daemon, board, &ids).await.map(|(_, z)| z), zs);
                }
                drop(updates);
                worker.await;
            });
        }
    }

    fn png(path: &Path, left: [u8; 4], right: [u8; 4]) {
        let raster = RgbaImage::from_fn(512, 256, |x, _| Rgba(if x < 256 { left } else { right }));
        PngEncoder::new_with_quality(
            File::create(path).unwrap(),
            CompressionType::Fast,
            FilterType::NoFilter,
        )
        .write_image(&raster, 512, 256, ExtendedColorType::Rgba8)
        .unwrap();
    }

    async fn fetch(
        link: &Link,
        scene: &Scene,
        id: &str,
    ) -> Result<Option<Arc<RenderImage>>, PreviewError> {
        image_preview(
            link,
            &scene.board,
            scene.opening.as_deref().expect("daemon's board opening"),
            id,
            scene.object(id).unwrap().rev,
            MAX_PIXELS,
            pending(),
        )
        .await
        .map(|preview| preview.map(|preview| preview.image))
    }

    async fn rendered(link: &Link, scene: &Scene, id: &str, size: (i32, i32)) -> Arc<RenderImage> {
        let image = fetch(link, scene, id)
            .await
            .unwrap_or_else(|err| panic!("{id} preview: {err}"))
            .unwrap_or_else(|| panic!("expected a raster preview of {id}"));
        let actual = image.size(0);
        assert_eq!((actual.width.0, actual.height.0), size, "{id}");
        assert_eq!(
            image.as_bytes(0).unwrap().len(),
            (size.0 * size.1 * 4) as usize,
            "{id}"
        );
        image
    }

    fn pixel(image: &RenderImage, x: usize, y: usize) -> [u8; 4] {
        let at = 4 * (y * image.size(0).width.0 as usize + x);
        image.as_bytes(0).unwrap()[at..at + 4].try_into().unwrap()
    }

    fn refused<T>(reply: Result<Option<T>, PreviewError>, expected: &str) {
        match reply {
            Err(PreviewError::Transport(TransportError::Server { code, message })) => {
                assert_eq!(code, expected, "{message}");
            }
            Err(err) => panic!("expected {expected}, got {err}"),
            Ok(_) => panic!("expected {expected}, got a successful preview reply"),
        }
    }

    #[test]
    fn real_daemon_image_previews_follow_the_selected_board_and_object_revision() {
        let daemon = Daemon::start();
        let root = daemon.dir.0.join("first");
        let other = daemon.dir.0.join("second");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&other).unwrap();
        png(&root.join("raster.png"), RED, BLUE);
        png(&root.join("alpha.png"), HALF_GREEN, CLEAR);
        png(&other.join("raster.png"), BLUE, RED);
        png(&other.join("replacement.png"), GREEN, GREEN);
        let jpeg = RgbImage::from_pixel(256, 512, Rgb([30, 140, 225]));
        JpegEncoder::new_with_quality(File::create(root.join("portrait.jpg")).unwrap(), 90)
            .encode_image(&jpeg)
            .unwrap();
        fs::write(
            root.join("vector.svg"),
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="512" height="256"/>"#,
        )
        .unwrap();

        within_deadline(async {
            let first = daemon.rpc("board.open", json!({"root": root})).await;
            let first = first["board"].as_str().unwrap();
            let png = daemon.add_image(first, "raster.png").await;
            let jpeg = daemon.add_image(first, "portrait.jpg").await;
            let alpha = daemon.add_image(first, "alpha.png").await;
            let svg = daemon.add_image(first, "vector.svg").await;
            let missing = daemon.add_image(first, "missing.png").await;
            let id = png["id"].as_str().unwrap();

            let second = daemon.rpc("board.open", json!({"root": other})).await;
            let second = second["board"].as_str().unwrap();
            assert_ne!(first, second);
            daemon.rpc("board.close", json!({"board": second})).await;
            let snapshot = daemon
                .dir
                .0
                .join("home/boards")
                .join(format!("{second}.json"));
            // Restore the same object ID, revision and relative path on a different root.
            let mut duplicate = png.clone();
            for key in ["createdAt", "updatedAt", "contentUpdatedAt"] {
                if let Some(value) = duplicate.get_mut(key) {
                    *value = json!("2025-10-09T08:53:20Z");
                }
            }
            fs::write(
                snapshot,
                serde_json::to_vec(&json!({"format": 3, "id": second, "root": other,
                    "revision": png["rev"], "objects": [duplicate]}))
                .unwrap(),
            )
            .unwrap();
            let restored = daemon.rpc("board.open", json!({"root": other})).await;
            assert_eq!(restored["objects"], 1);
            let unscoped = daemon
                .request("image.preview", json!({"id": id, "maxPixels": MAX_PIXELS}))
                .await;
            assert_eq!(unscoped["error"]["code"], "invalid_params", "{unscoped}");

            let link = Link::Socket(daemon.socket.clone());
            let mut follower = Follower::new(link.clone());
            let (updates, host, _answers, worker) =
                follower.connect(BoardTarget::Explicit(first.into()));
            let worker = smol::spawn(worker);
            let before = next_scene(&updates).await;
            assert_eq!(before.board, first);

            let rgb = rendered(&link, &before, id, (128, 64)).await;
            assert_eq!(pixel(&rgb, 32, 32), [0, 0, 255, 255]);
            assert_eq!(pixel(&rgb, 96, 32), [255, 0, 0, 255]);
            let transparent =
                rendered(&link, &before, alpha["id"].as_str().unwrap(), (128, 64)).await;
            assert_eq!(pixel(&transparent, 32, 32), HALF_GREEN);
            assert_eq!(pixel(&transparent, 96, 32), CLEAR);
            let portrait = rendered(&link, &before, jpeg["id"].as_str().unwrap(), (64, 128)).await;
            let actual = pixel(&portrait, 32, 64);
            let expected = [225, 140, 30, 255];
            assert!(
                actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 3),
                "JPEG BGRA pixel {actual:?} differs from {expected:?}",
            );
            assert!(
                fetch(&link, &before, svg["id"].as_str().unwrap())
                    .await
                    .unwrap_or_else(|err| panic!("SVG preview: {err}"))
                    .is_none(),
                "SVG should select the original",
            );
            refused(
                fetch(&link, &before, missing["id"].as_str().unwrap()).await,
                "not_found",
            );

            let _answers = host.switch(open_board(second, "Second", None, None)).unwrap();
            assert!(matches!(
                updates.recv().await.unwrap(),
                BoardUpdate::Selected(Some(board)) if board.id == second
            ));
            let switched = next_scene(&updates).await;
            assert_eq!(switched.board, second);
            let rev = switched.object(id).unwrap().rev;
            assert_eq!(rev, before.object(id).unwrap().rev);
            let duplicate = rendered(&link, &switched, id, (128, 64)).await;
            assert_eq!(pixel(&duplicate, 32, 32), [255, 0, 0, 255]);
            assert_eq!(pixel(&duplicate, 96, 32), [0, 0, 255, 255]);
            let opening = switched.opening.as_deref().unwrap();
            refused(
                image_preview(
                    &link,
                    second,
                    before.opening.as_deref().unwrap(),
                    id,
                    rev,
                    MAX_PIXELS,
                    pending(),
                )
                .await,
                "conflict",
            );

            daemon
                .rpc(
                    "object.update",
                    json!({"board": second, "opening": opening, "id": id, "rev": rev,
                        "props": {"path": "replacement.png"}}),
                )
                .await;
            let updated = next_scene(&updates).await;
            let replacement = rendered(&link, &updated, id, (128, 64)).await;
            assert_eq!(pixel(&replacement, 32, 32), GREEN);
            refused(
                image_preview(&link, second, opening, id, rev, MAX_PIXELS, pending()).await,
                "conflict",
            );
            drop(updates);
            worker.await;
        });
    }

    #[test]
    fn real_daemon_note_preview_reads_the_full_revision_over_socket_and_custom_relay() {
        let daemon = Daemon::start();
        let root = daemon.dir.0.join("notes");
        fs::create_dir(&root).unwrap();
        let script = r#"import socket, sys
with socket.socket(socket.AF_UNIX) as stream:
    stream.connect(sys.argv[1])
    stream.sendall(sys.stdin.buffer.readline())
    sys.stdout.buffer.write(stream.makefile("rb").readline())
"#;
        let socket = daemon.socket.to_str().unwrap();
        assert!(!socket.contains('\''));
        let relay = Relay::command(&format!("python3 -c '{script}' '{socket}'")).unwrap();
        let links = [Link::Socket(daemon.socket.clone()), Link::Relay(relay)];

        within_deadline(async {
            let opened = daemon.rpc("board.open", json!({"root": root})).await;
            let board = opened["board"].as_str().unwrap();
            let markdown = format!("{}The end.", "# Notes\n\n- One item\n".repeat(100));
            let created = daemon
                .rpc(
                    "object.create",
                    json!({"board": board, "type": "note",
                        "props": {"title": "Notes", "markdown": markdown},
                        "frame": {"x": 0, "y": 0, "w": 200, "h": 100}}),
                )
                .await;
            let id = created["object"]["id"].as_str().unwrap();
            let rev = created["object"]["rev"].as_u64().unwrap();
            let snapshot = daemon.rpc("board.get", json!({"board": board})).await;
            assert!(
                snapshot["objects"][0]["props"]["markdown"]
                    .as_str()
                    .is_some_and(|preview| !preview.contains("The end."))
            );
            for link in &links {
                let note = note_preview(link, board, id, rev, pending()).await.unwrap();
                assert_eq!(note.id, id);
                assert_eq!(note.rev, rev);
                assert_eq!(note.title, "Notes");
                assert_eq!(note.markdown, markdown);
            }

            let updated = daemon
                .rpc(
                    "object.update",
                    json!({"board": board, "opening": snapshot["opening"], "id": id, "rev": rev,
                        "props": {"markdown": "Replacement"}}),
                )
                .await;
            let new_rev = updated["object"]["rev"].as_u64().unwrap();
            assert!(new_rev > rev);
            for link in &links {
                assert!(matches!(
                    note_preview(link, board, id, rev, pending()).await,
                    Err(PreviewError::RevisionChanged { expected, received })
                        if expected == rev && received == new_rev
                ));
            }
        });
    }

    #[test]
    fn a_note_preview_rejects_another_object_or_kind() {
        let (_dir, path, listener) = listen();
        let link = Link::Socket(path);
        within_deadline(async {
            for (id, kind) in [("obj_other", "note"), ("obj_note", "image")] {
                let client = note_preview(&link, BOARD, "obj_note", 7, pending());
                let server = async {
                    let mut peer = Peer(BufReader::new(listener.accept().await.unwrap().0));
                    peer.expect_note_read("obj_note", Some(BOARD)).await;
                    peer.send(json!({"id": NOTE_ID, "ok": true, "result": {"object": {
                        "id": id, "type": kind, "rev": 7, "props": {"markdown": "not this note"}
                    }}}))
                    .await;
                };
                let (reply, ()) = future::zip(client, server).await;
                assert!(matches!(
                    reply,
                    Err(PreviewError::Transport(TransportError::InvalidReply(_)))
                ));
            }
        });
    }

    #[test]
    fn a_large_note_preview_uses_the_transport_line_limit() {
        let (_dir, path, listener) = listen();
        let link = Link::Socket(path);
        within_deadline(async {
            let mut markdown = "x".repeat(5 * 1024 * 1024 - 4);
            markdown.push_str("\nEnd");
            let client = note_preview(&link, BOARD, "obj_note", 7, pending());
            let server = async {
                let mut peer = Peer(BufReader::new(listener.accept().await.unwrap().0));
                peer.expect_note_read("obj_note", Some(BOARD)).await;
                peer.note("obj_note", 7, &markdown).await;
            };
            let (reply, ()) = future::zip(client, server).await;
            assert!(
                reply.unwrap().markdown == markdown,
                "full note was not preserved"
            );

            let client = note_preview(&link, BOARD, "obj_note", 7, pending());
            let server = async {
                let mut peer = Peer(BufReader::new(listener.accept().await.unwrap().0));
                peer.expect_note_read("obj_note", Some(BOARD)).await;
                let chunk = [b' '; 8192];
                let stream = peer.0.get_mut();
                for _ in 0..4096 {
                    stream.write_all(&chunk).await.unwrap();
                }
                stream.write_all(b"\n").await.unwrap();
            };
            let (reply, ()) = future::zip(client, server).await;
            assert!(matches!(
                reply,
                Err(PreviewError::Transport(TransportError::ReplyTooLarge))
            ));
        });
    }

    async fn legacy_note_peer(listener: &UnixListener) -> Peer {
        let mut peer = Peer(BufReader::new(listener.accept().await.unwrap().0));
        peer.expect_note_read("obj_note", Some(BOARD)).await;
        peer.send(json!({"id": NOTE_ID, "ok": false, "error": {
            "code": "invalid_params", "message": "unknown param board"
        }}))
        .await;
        let subscription = peer.read().await;
        assert_eq!(subscription["method"], "events.subscribe");
        assert_eq!(subscription["params"]["board"], Value::Null);
        let events = subscription["params"]["events"].as_array().unwrap();
        assert!(events.contains(&json!("board.opened")));
        assert!(events.contains(&json!("board.closed")));
        peer.ack(subscription["id"].clone()).await;
        peer
    }

    #[test]
    fn a_legacy_note_preview_requires_the_selected_board_alone_on_both_sides_of_the_read() {
        let (_dir, path, listener) = listen();
        let link = Link::Socket(path);
        let alone = json!([{"board": BOARD, "open": true}, {"board": OTHER, "open": false}]);
        let both = json!([
            {"board": BOARD, "open": true},
            {"board": OTHER, "open": true, "archived": true},
        ]);
        let wrong_board = json!([{"board": OTHER, "open": true}]);
        within_deadline(async {
            for (before, after) in [
                (&alone, Some(&alone)),
                (&both, None),
                (&wrong_board, None),
                (&alone, Some(&both)),
            ] {
                let client = note_preview(&link, BOARD, "obj_note", 7, pending());
                let server = async {
                    let mut peer = legacy_note_peer(&listener).await;
                    peer.list(before.clone()).await;
                    if let Some(after) = after {
                        peer.expect_note_read("obj_note", None).await;
                        peer.note("obj_note", 7, "the full legacy note").await;
                        peer.list(after.clone()).await;
                    }
                    assert!(peer.0.fill_buf().await.unwrap().is_empty());
                };
                let (reply, ()) = future::zip(client, server).await;
                if after == Some(&alone) {
                    assert_eq!(reply.unwrap().markdown, "the full legacy note");
                } else {
                    assert!(matches!(
                        reply,
                        Err(PreviewError::Transport(TransportError::AmbiguousNote))
                    ));
                }
            }
        });
    }

    #[test]
    fn a_legacy_note_preview_rejects_lifecycle_races_even_when_the_listings_agree() {
        let (_dir, path, listener) = listen();
        let link = Link::Socket(path);
        let alone = json!([{"board": BOARD, "open": true}]);
        within_deadline(async {
            for (event, board, before_read) in [
                ("board.opened", OTHER, true),
                ("board.opened", OTHER, false),
                ("board.closed", BOARD, false),
                ("board.opened", BOARD, false),
            ] {
                let client = note_preview(&link, BOARD, "obj_note", 7, pending());
                let server = async {
                    let mut peer = legacy_note_peer(&listener).await;
                    if !before_read {
                        peer.list(alone.clone()).await;
                        peer.expect_note_read("obj_note", None).await;
                        peer.note("obj_note", 7, "same id and revision, wrong text")
                            .await;
                    }
                    let id = peer.expect_list().await;
                    let event = json!({"event": event, "board": board, "data": {}});
                    let listing = json!({"id": id, "ok": true, "result": {"boards": alone}});
                    peer.0
                        .get_mut()
                        .write_all(format!("{event}\n{listing}\n").as_bytes())
                        .await
                        .unwrap();
                    assert!(peer.0.fill_buf().await.unwrap().is_empty());
                };
                let (reply, ()) = future::zip(client, server).await;
                assert!(matches!(
                    (board, reply),
                    (OTHER, Err(PreviewError::Transport(TransportError::AmbiguousNote)))
                        | (BOARD, Err(PreviewError::Transport(TransportError::Unsent)))
                ));
            }
        });
    }

    #[test]
    fn cancelling_a_note_preview_closes_its_connection_without_the_reply() {
        let (_dir, path, listener) = listen();
        let link = Link::Socket(path);
        within_deadline(async {
            let (cancel, stopped) = smol::channel::bounded(1);
            let client = note_preview(&link, BOARD, "obj_note", 7, async move {
                stopped.recv().await.unwrap()
            });
            let server = async {
                let mut peer = Peer(BufReader::new(listener.accept().await.unwrap().0));
                peer.expect_note_read("obj_note", Some(BOARD)).await;
                cancel.send(()).await.unwrap();
                assert!(peer.0.fill_buf().await.unwrap().is_empty());
            };
            let (reply, ()) = future::zip(client, server).await;
            assert!(matches!(
                reply,
                Err(PreviewError::Transport(TransportError::Io { source, .. }))
                    if source.kind() == std::io::ErrorKind::Interrupted
            ));
        });
    }

    #[test]
    fn real_daemon_image_preview_accepts_a_near_limit_escaped_line() {
        let daemon = Daemon::start();
        let root = daemon.dir.0.join("large");
        fs::create_dir(&root).unwrap();
        let file = File::create(root.join("noise.png")).unwrap();
        let mut noise = 1u32;
        let source = RgbImage::from_fn(2049, 682, |_, y| {
            if y == 0 {
                return Rgb([255, 0, 0]);
            }
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let [r, g, b, _] = noise.to_le_bytes();
            Rgb([r, g, b])
        });
        PngEncoder::new_with_quality(&file, CompressionType::Fast, FilterType::NoFilter)
            .write_image(&source, 2049, 682, ExtendedColorType::Rgb8)
            .unwrap();
        // easld sends a raster only if it is smaller than the source, even for a 1px downscale.
        assert!(file.metadata().unwrap().len() <= PNG_LIMIT as u64);
        file.set_len(PNG_LIMIT as u64).unwrap();

        within_deadline(async {
            let opened = daemon.rpc("board.open", json!({"root": root})).await;
            let board = opened["board"].as_str().unwrap();
            let snapshot = daemon.rpc("board.get", json!({"board": board})).await;
            let opening = snapshot["opening"].as_str().unwrap();
            let object = daemon.add_image(board, "noise.png").await;
            let id = object["id"].as_str().unwrap();
            let rev = object["rev"].as_u64().unwrap();

            let stream = UnixStream::connect(&daemon.socket).await.unwrap();
            let mut peer = Peer(BufReader::new(stream));
            peer.send(
                json!({"id": "easl-viewer-image", "method": "image.preview", "params": {
                    "id": id, "board": board, "opening": opening, "rev": rev, "maxPixels": 2048,
                }}),
            )
            .await;
            let mut wire = String::new();
            peer.0.read_line(&mut wire).await.unwrap();
            let reply: Value = serde_json::from_str(&wire).unwrap();
            let data = reply["result"]["data"].as_str().expect("daemon raster");
            assert!(data.len() <= BASE64_LIMIT);
            assert!(
                wire.len() > BASE64_LIMIT + ENVELOPE_LIMIT,
                "daemon wire line only {} bytes ({} bytes of base64)",
                wire.len(),
                data.len(),
            );

            let image = image_preview(
                &Link::Socket(daemon.socket.clone()),
                board,
                opening,
                id,
                rev,
                2048,
                pending(),
            )
            .await
            .unwrap_or_else(|err| panic!("escaped preview: {err}"))
            .expect("decoded raster")
            .image;
            let size = image.size(0);
            assert_eq!((size.width.0, size.height.0), (2048, 682));
            assert_eq!(pixel(&image, 1024, 0), [0, 0, 255, 255]);
        });
    }

    #[test]
    fn socket_image_preview_rejects_oversized_base64_png_and_wire() {
        let (_dir, path, listener) = listen();
        within_deadline(async {
            for (extra, reason) in [
                (1, "encoded preview is too large"),
                (0, "decoded PNG is too large"),
            ] {
                let link = Link::Socket(path.clone());
                let client = image_preview(&link, BOARD, "opening", "obj_image", 1, 128, pending());
                let server = async {
                    let mut peer = Peer(BufReader::new(listener.accept().await.unwrap().0));
                    let request = peer.read().await;
                    peer.send(json!({"id": request["id"], "ok": true, "result": {
                        "kind": "preview", "opening": "opening", "width": 1, "height": 1,
                        "data": "A".repeat(BASE64_LIMIT + extra),
                    }}))
                    .await;
                };
                let (reply, ()) = future::zip(client, server).await;
                assert!(matches!(reply, Err(PreviewError::Invalid(actual)) if actual == reason));
            }

            let link = Link::Socket(path);
            let client = image_preview(&link, BOARD, "opening", "obj_image", 1, 128, pending());
            let server = async {
                let mut peer = Peer(BufReader::new(listener.accept().await.unwrap().0));
                let request = peer.read().await;
                let mut wire = serde_json::to_vec(
                    &json!({"id": request["id"], "ok": true, "result": {"kind": "original"}}),
                )
                .unwrap();
                wire.resize(2 * BASE64_LIMIT + ENVELOPE_LIMIT, b' ');
                wire.push(b'\n');
                peer.0.get_mut().write_all(&wire).await.unwrap();
            };
            let (reply, ()) = future::zip(client, server).await;
            assert!(matches!(
                reply,
                Err(PreviewError::Transport(TransportError::ReplyTooLarge))
            ));
        });
    }

    #[test]
    fn a_pending_image_preview_does_not_hold_up_board_updates() {
        let (_dir, path, listener) = listen();
        within_deadline(async {
            let (mut board, updates, worker) = follow(&listener, &path).await;
            board.subscribe().await;
            board.expect_get().await;
            board.snapshot(BOARD, 1, false).await;
            assert_eq!(next_scene(&updates).await.revision, 1);

            let request = smol::spawn(async move {
                image_preview(
                    &Link::Socket(path),
                    BOARD,
                    "opening",
                    "obj_image",
                    1,
                    MAX_PIXELS,
                    pending(),
                )
                .await
            });
            let (stream, _) = listener.accept().await.unwrap();
            let mut image = Peer(BufReader::new(stream));
            let pending = image.read().await;
            assert_eq!(pending["method"], "image.preview");

            board.event("object.updated", BOARD).await;
            board.expect_get().await;
            board.snapshot(BOARD, 2, false).await;
            assert_eq!(next_scene(&updates).await.revision, 2);

            image
                .send(json!({"id": pending["id"], "ok": true, "result": {"kind": "original"}}))
                .await;
            assert!(
                request
                    .await
                    .unwrap_or_else(|err| panic!("{err}"))
                    .is_none()
            );
            drop(updates);
            worker.await.unwrap();
        });
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn review_creates_a_live_diff_on_the_board_host() {
        use easl_desktop::{Edit, EditAction, EditOutcome, Frame};
        let daemon = Daemon::start();
        let root = daemon.dir.0.join("review");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q"]);
        let source = root.join("sample");
        fs::write(&source, "main\n").unwrap();
        git(&root, &["add", "sample"]);
        git(&root, &["commit", "-qm", "main"]);
        git(&root, &["checkout", "-qb", "feature"]);
        fs::write(&source, "branch\n").unwrap();
        git(&root, &["commit", "-qam", "branch"]);
        fs::write(&source, "branch\nworking\n").unwrap();
        within_deadline(async {
            let board = daemon.rpc("board.open", json!({"root": root})).await;
            let board = board["board"].as_str().unwrap();
            let link = Link::Socket(daemon.socket.clone());
            let mut follower = Follower::new(link.clone());
            let (updates, host, _, worker) = follower.connect(BoardTarget::Explicit(board.into()));
            let worker = smol::spawn(worker);
            let scene = next_scene(&updates).await;
            let opening = scene.opening.as_deref().unwrap();
            for (step, base) in [(1, "HEAD"), (2, "merge-base"), (3, "missing-ref")] {
                host.edit(Edit {
                    epoch: scene.epoch,
                    viewer: "vw_review_changes".into(),
                    step,
                    action: EditAction::CreateChanges {
                        frame: Frame { x: 0., y: 0., w: 400., h: 250. },
                        base: base.into(),
                        root: None,
                    },
                }).unwrap();
                let id = loop {
                    match updates.recv().await.unwrap() {
                        BoardUpdate::Edited { result: Ok(EditOutcome::Created(id)), .. } => break id,
                        BoardUpdate::Sample(_) => continue,
                        other => panic!("expected a diff tile, got {other:?}"),
                    }
                };
                let preview = changes_preview(
                    &link, ChangesRequest { board, opening, id: &id, rev: 1, start: None },
                    std::future::pending(),
                ).await;
                if base == "missing-ref" {
                    assert!(matches!(preview, Err(PreviewError::Transport(TransportError::Server { code, message }))
                        if code == "not_found" && message.contains("missing-ref")));
                } else {
                    let preview = preview.unwrap();
                    assert!(preview.lines.iter().any(|line| line.as_ref() == "+working"));
                    assert_eq!(preview.lines.iter().any(|line| line.as_ref() == "-main"), base == "merge-base");
                    assert!(preview.changes.is_some());
                }
            }
            drop(updates);
            worker.await;
        });
    }

    async fn create_ranged_code(
        host: &Host,
        updates: &Receiver<BoardUpdate>,
        epoch: u64,
        step: u64,
        (path, line): (&str, usize),
        reference: Option<easl_desktop::CodeRef>,
        require_location: bool,
    ) -> Result<easl_desktop::EditOutcome, TransportError> {
        use easl_desktop::{Edit, EditAction, Frame};
        host.edit(Edit {
            epoch,
            viewer: "vw_ranged_code".into(),
            step,
            action: EditAction::CreateCode {
                frame: Frame { x: 0., y: 0., w: 400., h: 250. },
                path: path.into(),
                range: Some(line..=line),
                reference,
                require_location,
            },
        }).unwrap();
        loop {
            match updates.recv().await.unwrap() {
                BoardUpdate::Edited { epoch: actual, result } => {
                    assert_eq!(actual, epoch);
                    return result;
                }
                BoardUpdate::Sample(_) => continue,
                other => panic!("expected a create verdict, got {other:?}"),
            }
        }
    }

    #[test]
    fn go_to_validation_finds_the_tile_created_after_an_empty_verdict() {
        let daemon = Daemon::start();
        within_deadline(async {
            for concurrent in [false, true] {
                let root = daemon.dir.0.join(if concurrent { "concurrent" } else { "repeat" });
                fs::create_dir(&root).unwrap();
                fs::write(root.join("justfile"), "first\nsecond\n").unwrap();
                let board = daemon.rpc("board.open", json!({"root": root})).await;
                let board = board["board"].as_str().unwrap();
                let mut follower = Follower::new(Link::Socket(daemon.socket.clone()));
                let (updates, host, _, worker) = follower.connect(BoardTarget::Explicit(board.into()));
                let worker = smol::spawn(worker);
                let epoch = next_scene(&updates).await.epoch;
                host.validate_code_location(epoch, 1, "./justfile".into(), Some(2..=2), false).unwrap();
                let empty = code_verdict(&updates, epoch, 1).await.unwrap();
                assert!(empty.matches.is_some_and(|matches| matches.is_empty()));

                let winner = if concurrent {
                    let reply = daemon.rpc("object.create", json!({
                        "board": board, "type": "code", "props": {"path": "./justfile"},
                    })).await;
                    Some(reply["object"]["id"].as_str().unwrap().to_owned())
                } else {
                    None
                };
                let created = create_ranged_code(&host, &updates, epoch, 1, (&empty.path, 2), None, true).await;
                let id = match (winner, created) {
                    (None, Ok(easl_desktop::EditOutcome::Created(id))) => id,
                    (Some(id), Err(TransportError::Server { code, .. })) if code == "conflict" => id,
                    (winner, result) => panic!("winner {winner:?}, create verdict {result:?}"),
                };

                host.validate_code_location(epoch, 2, empty.path, Some(2..=2), false).unwrap();
                let matches = code_verdict(&updates, epoch, 2).await.unwrap().matches.unwrap();
                assert_eq!(matches, [(id.clone(), 1)].into());
                let after = daemon.rpc("board.get", json!({"board": board})).await;
                let objects = after["objects"].as_array().unwrap();
                assert_eq!(objects.len(), 1, "{objects:?}");
                assert_eq!(objects[0]["id"], id);
                drop(updates);
                worker.await;
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn create_code_with_a_range_never_opens_refused_sources() {
        use std::{ffi::CString, io::Read, os::fd::FromRawFd, os::unix::ffi::OsStrExt};
        let daemon = Daemon::start();
        let root = daemon.dir.0.join("board");
        let outside = daemon.dir.0.join("outside.go");
        fs::create_dir(&root).unwrap();
        fs::write(&outside, "private\n").unwrap();
        fs::write(root.join("inside.go"), "visible\n").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("escape.go")).unwrap();
        std::os::unix::fs::symlink("inside.go", root.join("alias.go")).unwrap();
        let fifo = CString::new(root.join("fifo.go").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        File::create(root.join("large.go")).unwrap().set_len((1 << 20) + 1).unwrap();
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(fd >= 0, "{}", std::io::Error::last_os_error());
        let mut opened = unsafe { File::from_raw_fd(fd) };
        for path in [&outside, &root.join("inside.go"), &root.join("fifo.go"), &root.join("large.go")] {
            let path = CString::new(path.as_os_str().as_bytes()).unwrap();
            assert!(unsafe { libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_OPEN) } >= 0,
                "{}", std::io::Error::last_os_error());
        }

        within_deadline(async {
            let board = daemon.rpc("board.open", json!({"root": root})).await;
            let board = board["board"].as_str().unwrap();
            let mut follower = Follower::new(Link::Socket(daemon.socket.clone()));
            let (updates, host, _, worker) = follower.connect(BoardTarget::Explicit(board.into()));
            let worker = smol::spawn(worker);
            let scene = next_scene(&updates).await;
            for (i, (path, expected)) in [
                (outside.to_str().unwrap(), "refused"), ("../outside.go", "refused"),
                ("escape.go", "refused"), ("alias.go", "refused"), ("fifo.go", "refused"),
                ("large.go", "unreadable"),
            ].into_iter().enumerate() {
                let result = create_ranged_code(
                    &host, &updates, scene.epoch, i as u64 + 1, (path, 1), None, false,
                ).await;
                assert!(matches!(&result, Err(TransportError::Server { code, .. }) if code == expected),
                    "{path}: {result:?}");
                let events = opened.read(&mut [0u8; 256]);
                assert!(matches!(&events, Err(err) if err.kind() == std::io::ErrorKind::WouldBlock),
                    "{path}: unexpected source open: {events:?}");
            }
            let after = daemon.rpc("board.get", json!({"board": board})).await;
            assert_eq!(after["objects"], json!([]));
            drop(updates);
            worker.await;
        });
    }

    #[test]
    fn create_code_opens_a_linked_worktree_or_ref_instead_of_the_board_copy() {
        use easl_desktop::{CodeRef, EditOutcome};
        let daemon = Daemon::start();
        let root = daemon.dir.0.join("repo");
        let worktree = daemon.dir.0.join("review");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q"]);
        fs::write(root.join("a.go"), "object copy\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "object version"]);
        git(&root, &["branch", "objects"]);
        git(&root, &["worktree", "add", "-qb", "review", worktree.to_str().unwrap()]);
        fs::write(root.join("a.go"), "board copy\n").unwrap();
        fs::write(worktree.join("a.go"), "review copy\n").unwrap();
        within_deadline(async {
            let board = daemon.rpc("board.open", json!({"root": root})).await;
            let board = board["board"].as_str().unwrap();
            let mut follower = Follower::new(Link::Socket(daemon.socket.clone()));
            let (updates, host, _, worker) = follower.connect(BoardTarget::Explicit(board.into()));
            let worker = smol::spawn(worker);
            let scene = next_scene(&updates).await;
            let in_worktree = root.join("../review/a.go");
            for (i, (path, reference, expected)) in [
                (in_worktree.to_str().unwrap(), None, "review copy"),
                ("a.go", Some(CodeRef { name: "review".into(), sha: None }), "review copy"),
                ("a.go", Some(CodeRef { name: "objects".into(), sha: None }), "object copy"),
            ].into_iter().enumerate() {
                let result = create_ranged_code(
                    &host, &updates, scene.epoch, i as u64 + 1, (path, 1), reference, false,
                ).await;
                let EditOutcome::Created(id) = result.unwrap() else { panic!("expected a code tile") };
                let view = daemon.rpc("code.preview", json!({
                    "board": board, "opening": scene.opening, "id": id,
                })).await;
                assert_eq!(view["lines"], json!([expected]), "{path}");
            }
            drop(updates);
            worker.await;
        });
    }

    #[test]
    fn strict_create_rechecks_a_location_after_validation() {
        use easl_desktop::EditOutcome;
        let daemon = Daemon::start();
        let root = daemon.dir.0.join("board");
        let source = root.join("justfile");
        fs::create_dir(&root).unwrap();
        fs::write(&source, "first\nsecond\n").unwrap();
        within_deadline(async {
            let board = daemon.rpc("board.open", json!({"root": root})).await;
            let board = board["board"].as_str().unwrap();
            let mut follower = Follower::new(Link::Socket(daemon.socket.clone()));
            let (updates, host, _, worker) = follower.connect(BoardTarget::Explicit(board.into()));
            let worker = smol::spawn(worker);
            let epoch = next_scene(&updates).await.epoch;
            for (path, line, expected) in [
                ("missing", 1, "not_found"),
                ("justfile", 3, "invalid_params"),
            ] {
                host.validate_code_location(epoch, 1, path.into(), Some(line..=line), false).unwrap();
                let result = code_verdict(&updates, epoch, 1).await;
                assert!(matches!(&result, Err(TransportError::Server { code, .. }) if code == expected),
                    "{path}:{line}: {result:?}");
            }

            host.validate_code_location(epoch, 2, "justfile".into(), Some(2..=2), false).unwrap();
            let location = code_verdict(&updates, epoch, 2).await.unwrap();
            assert_eq!(location.path, source.canonicalize().unwrap().to_str().unwrap());
            assert!(location.matches.is_some_and(|matches| matches.is_empty()));
            host.validate_code_location(epoch, 3, "./justfile".into(), Some(2..=2), false).unwrap();
            assert_eq!(code_verdict(&updates, epoch, 3).await.unwrap().path, location.path);
            let exact = create_ranged_code(
                &host, &updates, epoch, 1, ("justfile", 2), None, true,
            ).await;
            let EditOutcome::Created(id) = exact.unwrap() else { panic!("expected a code tile") };
            let view = daemon.rpc("code.preview", json!({"board": board, "id": id})).await;
            assert_eq!(view["highlightStart"], 2);

            fs::remove_file(&source).unwrap();
            let refused = create_ranged_code(
                &host, &updates, epoch, 2, ("justfile", 2), None, true,
            ).await;
            assert!(matches!(&refused, Err(TransportError::Server { code, .. }) if code == "not_found"),
                "{refused:?}");
            let after = daemon.rpc("board.get", json!({"board": board})).await;
            assert_eq!(after["objects"].as_array().unwrap().len(), 1, "{after}");

            let ordinary = create_ranged_code(
                &host, &updates, epoch, 3, ("justfile", 2), None, false,
            ).await;
            assert!(matches!(&ordinary, Ok(EditOutcome::Created(_))), "{ordinary:?}");
            drop(updates);
            worker.await;
        });
    }

    fn changes(
        link: &Link,
        board: &str,
        opening: &str,
        id: &str,
        rev: u64,
        start: Option<usize>,
    ) -> impl Future<Output = Result<CodePreview, PreviewError>> {
        let (link, board, opening, id) = (link.clone(), board.to_owned(), opening.to_owned(), id.to_owned());
        async move {
            let request = ChangesRequest { board: &board, opening: &opening, id: &id, rev, start };
            changes_preview(&link, request, pending()).await
        }
    }

    fn server_error(reply: Result<CodePreview, PreviewError>, expected: &str) -> String {
        match reply {
            Err(PreviewError::Transport(TransportError::Server { code, message })) => {
                assert_eq!(code, expected, "{message}");
                message
            }
            Err(err) => panic!("expected {expected}, got {err}"),
            Ok(_) => panic!("expected {expected}, got a diff"),
        }
    }

    #[test]
    fn real_daemon_changes_preview_reads_a_bounded_git_diff_over_socket_and_custom_relay() {
        let daemon = Daemon::start();
        let root = daemon.dir.0.join("repo");
        fs::create_dir(&root).unwrap();
        let numbered = |edited: bool| {
            (1..=400)
                .map(|n| if edited && n % 10 == 0 { format!("changed {n}\n") } else { format!("line {n}\n") })
                .collect::<String>()
        };
        fs::write(root.join("tracked.txt"), numbered(false)).unwrap();
        fs::write(root.join("huge.txt"), "").unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "base"]);
        fs::write(root.join("tracked.txt"), numbered(true)).unwrap();
        let script = r#"import socket, sys
with socket.socket(socket.AF_UNIX) as stream:
    stream.connect(sys.argv[1])
    stream.sendall(sys.stdin.buffer.readline())
    sys.stdout.buffer.write(stream.makefile("rb").readline())
"#;
        let socket = daemon.socket.to_str().unwrap();
        assert!(!socket.contains('\''));
        let relay = Relay::command(&format!("python3 -c '{script}' '{socket}'")).unwrap();
        let links = [Link::Socket(daemon.socket.clone()), Link::Relay(relay)];

        within_deadline(async {
            let opened = daemon.rpc("board.open", json!({"root": root})).await;
            let board = opened["board"].as_str().unwrap();
            let opening = daemon.rpc("board.get", json!({"board": board})).await["opening"]
                .as_str()
                .unwrap()
                .to_owned();
            let create = |paths: Value| {
                daemon.rpc(
                    "object.create",
                    json!({"board": board, "type": "changes", "props": {"paths": paths},
                        "frame": {"x": 0, "y": 0, "w": 400, "h": 300}, "overlap": "allow"}),
                )
            };
            let tracked = create(json!(["tracked.txt"])).await;
            let id = tracked["object"]["id"].as_str().unwrap();
            let rev = tracked["object"]["rev"].as_u64().unwrap();
            for link in &links {
                let diff = changes(link, board, &opening, id, rev, None).await.unwrap();
                assert_eq!((diff.start, diff.truncated, diff.highlight), (1, false, None));
                // 40 one-line edits, each a hunk of 3 + 2 + 3 rows and its header, after 4 file rows;
                // the last edit is the file's last line, with no context after it.
                assert_eq!(diff.total, 4 + 40 * 9 - 3, "{:?}", &diff.lines[..8]);
                assert_eq!(diff.lines.len(), 200);
                assert_eq!(&*diff.lines[0], "diff --git a/tracked.txt b/tracked.txt");
                assert_eq!(&*diff.lines[2], "--- a/tracked.txt");
                assert_eq!(&*diff.lines[3], "+++ b/tracked.txt");
                assert!(diff.lines[4].starts_with("@@ -7,7 +7,7 @@"), "{}", diff.lines[4]);
                assert_eq!(&*diff.lines[8], "-line 10");
                assert_eq!(&*diff.lines[9], "+changed 10");
                let tail = changes(link, board, &opening, id, rev, Some(300)).await.unwrap();
                assert_eq!((tail.start, tail.lines.len()), (300, 62));
                assert_eq!(&*tail.lines[61], "+changed 400");
                let nav = tail.changes.unwrap();
                assert_eq!(nav.target(0), Some(("tracked.txt", Some(332))));
                assert_eq!(nav.target(2), None, "hunk heading is not a source row");
                assert_eq!(nav.target(6), Some(("tracked.txt", Some(340))), "removed row");
                assert_eq!(nav.target(7), Some(("tracked.txt", Some(340))), "added row");
                let past = changes(link, board, &opening, id, rev, Some(9_000)).await.unwrap();
                assert_eq!((past.start, past.lines.len()), (361, 1));
            }

            // A diff past the daemon's byte cap ends on a whole line, marked truncated.
            fs::write(root.join("huge.txt"), format!("{}\n", "y".repeat(255)).repeat(6000)).unwrap();
            let huge = create(json!(["huge.txt"])).await;
            let (huge_id, huge_rev) = (huge["object"]["id"].as_str().unwrap(), huge["object"]["rev"].as_u64().unwrap());
            let capped = changes(&links[0], board, &opening, huge_id, huge_rev, Some(1_000_000)).await.unwrap();
            assert!(capped.truncated && capped.total < 6000 && capped.total > 3000, "{}", capped.total);
            assert!(capped.lines.iter().all(|line| line.starts_with('+') || line.starts_with('\\')));

            // A newer revision or another opening is a conflict, never another tile's diff.
            let updated = daemon
                .rpc(
                    "object.update",
                    json!({"board": board, "opening": opening, "id": id, "rev": rev,
                        "props": {"paths": ["tracked.txt", "huge.txt"]}}),
                )
                .await;
            let new_rev = updated["object"]["rev"].as_u64().unwrap();
            for link in &links {
                server_error(changes(link, board, &opening, id, rev, None).await, "conflict");
                server_error(changes(link, board, "old-opening", id, new_rev, None).await, "conflict");
                let both = changes(link, board, &opening, id, new_rev, None).await.unwrap();
                assert!(both.truncated && &*both.lines[0] == "diff --git a/huge.txt b/huge.txt");
            }

            // A path outside the repository is refused, and a note is not a changes tile.
            let outside = create(json!(["../elsewhere"])).await;
            let (outside_id, outside_rev) =
                (outside["object"]["id"].as_str().unwrap(), outside["object"]["rev"].as_u64().unwrap());
            server_error(changes(&links[0], board, &opening, outside_id, outside_rev, None).await, "refused");
            let note = daemon
                .rpc(
                    "object.create",
                    json!({"board": board, "type": "note", "props": {"markdown": "not a diff"},
                        "frame": {"x": 500, "y": 0, "w": 200, "h": 100}, "overlap": "allow"}),
                )
                .await;
            let (note_id, note_rev) = (note["object"]["id"].as_str().unwrap(), note["object"]["rev"].as_u64().unwrap());
            server_error(changes(&links[0], board, &opening, note_id, note_rev, None).await, "invalid_params");
        });
    }

    #[test]
    fn a_changes_preview_rejects_another_tile_opening_revision_or_window() {
        let (_dir, path, listener) = listen();
        let link = Link::Socket(path);
        let row = |line: &str| json!([line]);
        within_deadline(async {
            for (id, opening, rev, total, offset, lines) in [
                ("obj_other", "opening", 7, 1, 0, row("+a")),
                ("obj_changes", "other", 7, 1, 0, row("+a")),
                ("obj_changes", "opening", 8, 1, 0, row("+a")),
                ("obj_changes", "opening", 7, 2, 0, row("+a")),
                ("obj_changes", "opening", 7, 1, 1, row("+a")),
                ("obj_changes", "opening", 7, 1, 0, row("+a\nb")),
                ("obj_changes", "opening", 7, 1, 0, json!(["x".repeat(513)])),
            ] {
                let client = changes(&link, BOARD, "opening", "obj_changes", 7, None);
                let server = async {
                    let mut peer = Peer(BufReader::new(listener.accept().await.unwrap().0));
                    let request = peer.read().await;
                    assert_eq!(request["method"], "changes.preview");
                    assert_eq!(
                        request["params"],
                        json!({"board": BOARD, "opening": "opening", "id": "obj_changes", "rev": 7,
                            "offset": 0, "limit": 200})
                    );
                    peer.send(json!({"id": request["id"], "ok": true, "result": {
                        "id": id, "opening": opening, "rev": rev, "totalLines": total, "offset": offset,
                        "lines": lines, "truncated": false,
                    }}))
                    .await;
                };
                let (reply, ()) = future::zip(client, server).await;
                assert!(matches!(reply, Err(PreviewError::Invalid(_))), "{id} {opening} {rev} {total} {offset}");
            }
        });
    }

    #[test]
    fn an_older_host_refuses_changes_preview_by_name_and_an_oversized_reply_is_dropped() {
        let (_dir, path, listener) = listen();
        let link = Link::Socket(path);
        within_deadline(async {
            let client = changes(&link, BOARD, "opening", "obj_changes", 7, Some(201));
            let server = async {
                let mut peer = Peer(BufReader::new(listener.accept().await.unwrap().0));
                let request = peer.read().await;
                assert_eq!(request["params"]["offset"], 200);
                peer.send(json!({"id": request["id"], "ok": false, "error": {
                    "code": "invalid_params", "message": "unknown method changes.preview"
                }}))
                .await;
            };
            let (reply, ()) = future::zip(client, server).await;
            assert_eq!(server_error(reply, "invalid_params"), "unknown method changes.preview");

            let client = changes(&link, BOARD, "opening", "obj_changes", 7, None);
            let server = async {
                let mut peer = Peer(BufReader::new(listener.accept().await.unwrap().0));
                peer.read().await;
                let chunk = [b' '; 8192];
                let stream = peer.0.get_mut();
                // Exceed the escaped row and unshortened path budgets.
                for _ in 0..((200 * 512 * 6 + 6 * (1 << 20)) / 8192 + 4) {
                    if stream.write_all(&chunk).await.is_err() {
                        break;
                    }
                }
                let _ = stream.write_all(b"\n").await;
            };
            let (reply, ()) = future::zip(client, server).await;
            assert!(matches!(reply, Err(PreviewError::Transport(TransportError::ReplyTooLarge))));
        });
    }

    #[test]
    fn cancelling_a_changes_preview_closes_its_connection_and_board_updates_keep_flowing() {
        let (_dir, path, listener) = listen();
        within_deadline(async {
            let (mut board, updates, worker) = follow(&listener, &path).await;
            board.subscribe().await;
            board.expect_get().await;
            board.snapshot(BOARD, 1, false).await;
            assert_eq!(next_scene(&updates).await.revision, 1);

            let (cancel, stopped) = smol::channel::bounded(1);
            let link = Link::Socket(path.clone());
            let request = smol::spawn(async move {
                let request = ChangesRequest { board: BOARD, opening: "opening", id: "obj_changes", rev: 1, start: None };
                changes_preview(&link, request, async move { stopped.recv().await.unwrap() }).await
            });
            let (stream, _) = listener.accept().await.unwrap();
            let mut diff = Peer(BufReader::new(stream));
            assert_eq!(diff.read().await["method"], "changes.preview");

            // The board link reads on while the diff is pending.
            board.event("object.updated", BOARD).await;
            board.expect_get().await;
            board.snapshot(BOARD, 2, false).await;
            assert_eq!(next_scene(&updates).await.revision, 2);

            cancel.send(()).await.unwrap();
            assert!(diff.0.fill_buf().await.unwrap().is_empty(), "cancel closes the preview connection");
            // The tile has already dropped the job; nothing of the reply is kept.
            assert!(request.await.is_err());
            drop(updates);
            worker.await.unwrap();
        });
    }
}
