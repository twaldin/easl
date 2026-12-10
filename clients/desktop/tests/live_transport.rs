#![cfg(unix)]

use easl_desktop::{BoardUpdate, Link, Scene, TransportError, follow_board};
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
const GET_ID: &str = "easl-viewer-board";

struct SocketDir(PathBuf);

impl SocketDir {
    fn private() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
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
        let request = self.read().await;
        assert_eq!(request["method"], "events.subscribe");
        assert_eq!(request["params"]["board"], BOARD);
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
                "board.closed",
                "board.opened",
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

    async fn ack(&mut self, id: Value) {
        self.send(json!({"id": id, "ok": true, "result": {}})).await;
    }

    async fn expect_get(&mut self) {
        let request = self.read().await;
        assert_eq!(request["id"], GET_ID);
        assert_eq!(request["method"], "board.get");
        assert_eq!(request["params"], json!({"board": BOARD}));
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
    let (tx, rx) = smol::channel::bounded(4);
    let link = Link::Socket(path.to_owned());
    let worker = smol::spawn(async move { follow_board(&link, BOARD, tx).await });
    let (stream, _) = listener.accept().await.unwrap();
    (Peer(BufReader::new(stream)), rx, worker)
}

fn within_deadline(scenario: impl Future<Output = ()>) {
    smol::block_on(future::or(
        async {
            Timer::after(Duration::from_secs(3)).await;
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
        peer.snapshot(BOARD, 30, false).await;
        assert_eq!(next_scene(&updates).await.revision, 30);
        peer.expect_get().await;
        peer.event("board.closed", "brd_elsewhere").await;
        peer.event("object.updated", "brd_elsewhere").await;
        peer.event("object.some_future_event", BOARD).await;
        peer.snapshot(BOARD, 31, false).await;
        assert_eq!(next_scene(&updates).await.revision, 31);
        peer.expect_quiet().await;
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
    assert!(matches!(
        smol::block_on(follow_board(&Link::Socket("/".into()), "", tx)),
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
