//! The relay transport (`--ssh`, `--relay`) on every platform. This binary is its own harness
//! (`harness = false`): run with `RELAY_HOST` set, it is the relay process a test spawns, so no
//! test needs a shell or another program. As a relay it reports its pid and arguments to the
//! test, then carries its stdin and stdout to the test's host socket and back, like `nc -U -N`.

use easl_desktop::{
    Answer, Answers, ArrowEndpoint, BatchEdit, BoardTarget, BoardUpdate, Drawing, DrawingColor,
    DrawingStyle, Edit, EditAction, EditOutcome, Fill, Follower, Frame, Host, Link, OpenBoard, Relay,
    Scene, TransportError, answer_channel, follow_board,
};
use serde_json::{Value, json};
use smol::{
    Task, Timer,
    channel::Receiver,
    future,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use std::{
    env,
    future::Future,
    io::{self, Write},
    net,
    panic::{self, AssertUnwindSafe},
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

const BOARD: &str = "brd_relay";
const OTHER: &str = "brd_relay_other";
const GET_ID: &str = "easl-viewer-board";
const ANSWER_ID: &str = "easl-viewer-answer";
const EDIT_ID: &str = "easl-viewer-edit";
const VIEWER: &str = "vw_stdio_edit";
/// The test's host, where a relay process connects.
const RELAY_HOST: &str = "EASL_DESKTOP_TEST_RELAY_HOST";
/// How long a `--linger` relay runs on after its host hangs up.
const LINGER: Duration = Duration::from_millis(300);

type TestCase = (&'static str, fn(&TcpListener));

const TESTS: &[TestCase] = &[
    (
        "follows_a_board_through_a_relay_and_ends_it_when_the_viewer_leaves",
        follows_a_board_through_a_relay_and_ends_it_when_the_viewer_leaves,
    ),
    (
        "dropping_a_link_kills_its_relay",
        dropping_a_link_kills_its_relay,
    ),
    (
        "a_relay_that_exits_disconnects_with_its_status_and_last_words",
        a_relay_that_exits_disconnects_with_its_status_and_last_words,
    ),
    (
        "retry_starts_a_fresh_relay_that_recovers_the_board",
        retry_starts_a_fresh_relay_that_recovers_the_board,
    ),
    (
        "a_flood_on_stderr_cannot_stall_the_relay",
        a_flood_on_stderr_cannot_stall_the_relay,
    ),
    (
        "ssh_arguments_reach_the_relay_as_built",
        ssh_arguments_reach_the_relay_as_built,
    ),
    (
        "a_relay_that_cannot_start_says_so",
        a_relay_that_cannot_start_says_so,
    ),
    (
        "stopping_kills_and_reaps_a_relay_that_ignores_the_end_of_its_input",
        stopping_kills_and_reaps_a_relay_that_ignores_the_end_of_its_input,
    ),
    (
        "a_new_link_waits_until_the_last_relay_is_reaped_however_late_it_exits",
        a_new_link_waits_until_the_last_relay_is_reaped_however_late_it_exits,
    ),
    (
        "switching_hosts_reaps_the_old_custom_relay_and_its_helper",
        switching_hosts_reaps_the_old_custom_relay_and_its_helper,
    ),
    (
        "late_relay_helpers_stop_before_switch_retry_and_quit",
        late_relay_helpers_stop_before_switch_retry_and_quit,
    ),
    (
        "repeated_retries_start_one_replacement",
        repeated_retries_start_one_replacement,
    ),
    (
        "answers_use_the_relays_one_connection_and_leave_no_second_process",
        answers_use_the_relays_one_connection_and_leave_no_second_process,
    ),
    (
        "an_answer_in_flight_when_the_relay_dies_is_unconfirmed_and_the_relay_reaped",
        an_answer_in_flight_when_the_relay_dies_is_unconfirmed_and_the_relay_reaped,
    ),
    (
        "an_answer_through_a_relay_that_cannot_start_is_unsent",
        an_answer_through_a_relay_that_cannot_start_is_unsent,
    ),
    (
        "a_follower_lists_switches_and_answers_over_one_relay_reaped_before_a_retry",
        a_follower_lists_switches_and_answers_over_one_relay_reaped_before_a_retry,
    ),
    (
        "edits_and_replays_refresh_before_reporting_their_verdicts",
        edits_and_replays_refresh_before_reporting_their_verdicts,
    ),
    (
        "notes_are_created_saved_and_deleted_as_viewer_steps",
        notes_are_created_saved_and_deleted_as_viewer_steps,
    ),
    (
        "drawings_use_v2_creation_and_replay_through_the_live_link",
        drawings_use_v2_creation_and_replay_through_the_live_link,
    ),
    (
        "group_titles_and_shape_text_are_saved_as_viewer_steps",
        group_titles_and_shape_text_are_saved_as_viewer_steps,
    ),
    (
        "batch_gestures_name_one_step_and_refresh_before_their_verdicts",
        batch_gestures_name_one_step_and_refresh_before_their_verdicts,
    ),
    (
        "a_refused_create_names_its_opening_and_saves_again_in_the_reopened_one",
        a_refused_create_names_its_opening_and_saves_again_in_the_reopened_one,
    ),
    (
        "refused_edits_refresh_and_unavailable_edits_stay_unsent",
        refused_edits_refresh_and_unavailable_edits_stay_unsent,
    ),
    (
        "opening_replacement_and_switch_retire_queued_edits",
        opening_replacement_and_switch_retire_queued_edits,
    ),
    (
        "an_in_flight_edit_is_reported_after_the_reopened_board",
        an_in_flight_edit_is_reported_after_the_reopened_board,
    ),
    (
        "a_disconnected_edit_is_unconfirmed_and_queued_edits_unsent",
        a_disconnected_edit_is_unconfirmed_and_queued_edits_unsent,
    ),
    (
        "edits_require_a_named_opening",
        edits_require_a_named_opening,
    ),
];

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "relay-helper") {
        thread::sleep(Duration::from_secs(12));
        return ExitCode::SUCCESS;
    }
    if let Ok(host) = env::var(RELAY_HOST) {
        return relay(&host, args);
    }
    let listener = net::TcpListener::bind("127.0.0.1:0").unwrap();
    // SAFETY: this is the only thread. Binding std's listener starts none, and smol's reactor
    // starts only once the listener joins it below. Every relay a test spawns inherits the address.
    unsafe { env::set_var(RELAY_HOST, listener.local_addr().unwrap().to_string()) };
    let listener = TcpListener::try_from(listener).unwrap();

    let filters: Vec<_> = args.iter().filter(|arg| !arg.starts_with('-')).collect();
    let tests: Vec<_> = TESTS
        .iter()
        .filter(|(name, _)| filters.is_empty() || filters.iter().any(|f| name.contains(f.as_str())))
        .collect();
    println!("\nrunning {} tests", tests.len());
    let mut failed = Vec::new();
    for (name, test) in &tests {
        let passed = panic::catch_unwind(AssertUnwindSafe(|| test(&listener))).is_ok();
        println!("test {name} ... {}", if passed { "ok" } else { "FAILED" });
        if !passed {
            failed.push(name);
        }
    }
    println!(
        "\ntest result: {}. {} passed; {} failed\n",
        if failed.is_empty() { "ok" } else { "FAILED" },
        tests.len() - failed.len(),
        failed.len(),
    );
    if failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(101)
    }
}

/// The relay process. `--hold` keeps it running after its stdin ends, so only a kill ends it;
/// `--linger` keeps it running for `LINGER` after its host hangs up; `--flood-stderr` first writes
/// more to stderr than a pipe holds. It exits 3 once the host hangs up.
fn relay(host: &str, args: Vec<String>) -> ExitCode {
    let mut upstream = net::TcpStream::connect(host).unwrap();
    let helper = args
        .iter()
        .any(|arg| arg == "--with-helper")
        .then(relay_helper);
    let hello = json!({"pid": std::process::id(), "args": args, "helper": helper});
    writeln!(upstream, "{hello}").unwrap();
    if args.iter().any(|arg| arg == "--flood-stderr") {
        io::stderr().write_all(&vec![b'.'; 1 << 20]).unwrap();
        eprintln!();
    }
    let hold = args.iter().any(|arg| arg == "--hold");
    let late = args.iter().any(|arg| arg == "--helper-on-eof");
    let requests = upstream.try_clone().unwrap();
    thread::spawn(move || {
        pump(io::stdin(), &requests);
        if late {
            let _ = writeln!(&requests, "{}", json!({"late_helper": relay_helper()}));
        }
        if !hold {
            let _ = requests.shutdown(net::Shutdown::Write);
        }
    });
    pump(&upstream, io::stdout());
    eprintln!("relay: the host hung up");
    if args.iter().any(|arg| arg == "--linger") {
        thread::sleep(LINGER);
    }
    ExitCode::from(3)
}

fn relay_helper() -> u32 {
    std::process::Command::new(env::current_exe().unwrap())
        .arg("relay-helper")
        .stdin(std::process::Stdio::null())
        .spawn()
        .unwrap()
        .id()
}

/// Copies `from` to `to` one read at a time. Not `io::copy`: on Linux it splices a socket into a
/// pipe, holding the pipe while it waits on the socket, so the viewer's reads of that pipe would
/// wait too.
fn pump(mut from: impl io::Read, mut to: impl Write) {
    let mut chunk = [0; 8192];
    while let Ok(read @ 1..) = from.read(&mut chunk) {
        if to
            .write_all(&chunk[..read])
            .and_then(|()| to.flush())
            .is_err()
        {
            return;
        }
    }
}

fn helper(flags: &[&str]) -> Relay {
    let exe = env::current_exe().unwrap().display().to_string();
    assert!(!exe.contains('\''), "test binary path {exe:?} has a quote");
    Relay::command(&format!("'{exe}' relay {}", flags.join(" "))).unwrap()
}

struct Peer {
    wire: BufReader<TcpStream>,
    pid: u32,
    args: Vec<String>,
    helper: Option<u32>,
}

impl Peer {
    async fn accept(listener: &TcpListener) -> Self {
        let (stream, _) = listener.accept().await.unwrap();
        let mut wire = BufReader::new(stream);
        let hello = read(&mut wire).await;
        Self {
            wire,
            pid: hello["pid"].as_u64().unwrap() as u32,
            args: serde_json::from_value(hello["args"].clone()).unwrap(),
            helper: hello["helper"].as_u64().map(|pid| pid as u32),
        }
    }

    async fn send(&mut self, message: Value) {
        let mut line = serde_json::to_vec(&message).unwrap();
        line.push(b'\n');
        self.wire.get_mut().write_all(&line).await.unwrap();
    }

    async fn subscribe(&mut self) {
        self.subscribe_to(json!(BOARD)).await;
    }

    /// An `events.subscribe` to the board `board` names; null, as a [`Follower`] link subscribes,
    /// to every board.
    async fn subscribe_to(&mut self, board: Value) {
        let request = read(&mut self.wire).await;
        assert_eq!(request["method"], "events.subscribe");
        assert_eq!(request["params"]["board"], board);
        let mut events = vec![
            "object.created",
            "object.updated",
            "object.deleted",
            "attention.changed",
            "board.closed",
            "board.opened",
        ];
        events.extend(if cfg!(feature = "viewer") {
            &["client.changed"][..]
        } else {
            &[]
        });
        events.extend(["composer.returned", "composer.submitted"]);
        assert_eq!(request["params"]["events"], json!(events));
        self.send(json!({"id": request["id"], "ok": true, "result": {}}))
            .await;
    }

    async fn listing(&mut self, boards: &Value) {
        let request = read(&mut self.wire).await;
        assert_eq!(request["method"], "board.list");
        self.send(json!({"id": request["id"], "ok": true, "result": {"boards": boards}}))
            .await;
    }

    async fn expect_get(&mut self) {
        let request = read(&mut self.wire).await;
        assert_eq!(request["id"], GET_ID);
        assert_eq!(request["method"], "board.get");
        assert_eq!(request["params"], json!({"board": BOARD}));
    }

    async fn snapshot(&mut self, revision: u64) {
        self.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": revision, "objects": []
        }}))
        .await;
    }

    async fn load(&mut self, updates: &Receiver<BoardUpdate>, revision: u64) {
        self.subscribe().await;
        self.expect_get().await;
        self.snapshot(revision).await;
        assert_eq!(next_scene(updates).await.revision, revision);
    }

    /// [`Self::load`] for a [`Follower`] link, whose one subscription is to every board's events.
    async fn load_host(&mut self, updates: &Receiver<BoardUpdate>, revision: u64) {
        self.subscribe_to(Value::Null).await;
        self.expect_get().await;
        self.snapshot(revision).await;
        assert_eq!(next_scene(updates).await.revision, revision);
    }

    /// The relay's end of the host socket closes, as only its exit does for a relay that holds on.
    async fn expect_gone(mut self) {
        let mut rest = Vec::new();
        match self.wire.read_to_end(&mut rest).await {
            Ok(_) => assert!(rest.is_empty(), "relay sent more: {rest:?}"),
            Err(error) => assert!(
                matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                ),
                "{error}"
            ),
        }
        assert_reaped(self.pid).await;
    }
}

async fn read(wire: &mut BufReader<TcpStream>) -> Value {
    let mut line = String::new();
    wire.read_line(&mut line).await.unwrap();
    assert!(line.ends_with('\n'), "missing line: {line:?}");
    serde_json::from_str(&line).unwrap()
}

async fn assert_reaped(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !gone(pid) {
        assert!(Instant::now() < deadline, "relay {pid} was not reaped");
        Timer::after(Duration::from_millis(10)).await;
    }
}

fn follow(relay: &Relay) -> (Receiver<BoardUpdate>, Task<Result<(), TransportError>>) {
    let (updates, _answers, worker) = follow_answering(relay);
    (updates, worker)
}

fn follow_answering(
    relay: &Relay,
) -> (
    Receiver<BoardUpdate>,
    Answers,
    Task<Result<(), TransportError>>,
) {
    let (tx, rx) = smol::channel::bounded(4);
    let (answers, requests) = answer_channel();
    let link = Link::Relay(relay.clone());
    (
        rx,
        answers,
        smol::spawn(async move { follow_board(&link, BOARD, tx, requests).await }),
    )
}

fn follower(relay: Relay) -> Follower {
    Follower::new(Link::Relay(relay))
}

fn launched() -> BoardTarget {
    BoardTarget::Explicit(BOARD.to_owned())
}

/// What the viewer does for each link to the board it was launched with: it runs the worker to its
/// end.
fn start(follower: &mut Follower) -> (Receiver<BoardUpdate>, Task<()>) {
    let (updates, _host, _answers, worker) = follower.connect(launched());
    (updates, smol::spawn(worker))
}

fn within_deadline(scenario: impl Future<Output = ()>) {
    smol::block_on(future::or(
        async {
            Timer::after(Duration::from_secs(20)).await;
            panic!("relay transport did not complete the scripted exchange");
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

fn follows_a_board_through_a_relay_and_ends_it_when_the_viewer_leaves(listener: &TcpListener) {
    within_deadline(async {
        let (updates, worker) = follow(&helper(&["--hold"]));
        let mut peer = Peer::accept(listener).await;
        assert_eq!(peer.args, ["relay", "--hold"]);
        peer.load(&updates, 1).await;
        peer.send(json!({"event": "object.updated", "board": BOARD, "data": {}}))
            .await;
        peer.expect_get().await;
        peer.snapshot(2).await;
        assert_eq!(next_scene(&updates).await.revision, 2);
        drop(updates);
        worker.await.unwrap();
        peer.expect_gone().await;
    });
}

fn dropping_a_link_kills_its_relay(listener: &TcpListener) {
    within_deadline(async {
        let (updates, worker) = follow(&helper(&["--hold"]));
        let mut peer = Peer::accept(listener).await;
        peer.load(&updates, 1).await;
        drop(worker);
        peer.expect_gone().await;
        assert!(updates.recv().await.is_err());
    });
}

fn a_relay_that_exits_disconnects_with_its_status_and_last_words(listener: &TcpListener) {
    within_deadline(async {
        let (updates, worker) = follow(&helper(&[]));
        let mut peer = Peer::accept(listener).await;
        peer.load(&updates, 1).await;
        let pid = peer.pid;
        drop(peer);
        let error = worker.await.unwrap_err();
        let TransportError::RelayEnded { exit, said, .. } = &error else {
            panic!("expected the relay's diagnostic, got {error:?}");
        };
        assert_eq!(exit.and_then(|status| status.code()), Some(3), "{error}");
        assert_eq!(said.as_deref(), Some("relay: the host hung up"));
        let message = error.to_string();
        assert!(
            message.starts_with("read board stream: ")
                && message.ends_with("; relay said: relay: the host hung up"),
            "{message}"
        );
        assert!(
            updates.recv().await.is_err(),
            "a disconnect must leave the last sample in place"
        );
        assert_reaped(pid).await;
    });
}

fn retry_starts_a_fresh_relay_that_recovers_the_board(listener: &TcpListener) {
    within_deadline(async {
        let relay = helper(&[]);
        let (updates, worker) = follow(&relay);
        let mut peer = Peer::accept(listener).await;
        peer.load(&updates, 5).await;
        let first = peer.pid;
        drop(peer);
        assert!(worker.await.is_err());

        // R follows the same relay again, in a new process.
        let (updates, worker) = follow(&relay);
        let mut peer = Peer::accept(listener).await;
        assert_ne!(peer.pid, first);
        peer.load(&updates, 7).await;
        drop(updates);
        worker.await.unwrap();
    });
}

fn a_flood_on_stderr_cannot_stall_the_relay(listener: &TcpListener) {
    within_deadline(async {
        let (updates, worker) = follow(&helper(&["--flood-stderr"]));
        let mut peer = Peer::accept(listener).await;
        peer.load(&updates, 1).await;
        drop(peer);
        let error = worker.await.unwrap_err().to_string();
        assert!(
            error.ends_with("; relay said: relay: the host hung up"),
            "{error}"
        );
    });
}

fn ssh_arguments_reach_the_relay_as_built(listener: &TcpListener) {
    within_deadline(async {
        let exe = env::current_exe().unwrap().display().to_string();
        let relay = Relay::ssh(
            &exe,
            "tester@fixture-host",
            Some("~/easl state/it's \"here\".sock"),
        )
        .unwrap();
        let (updates, worker) = follow(&relay);
        let mut peer = Peer::accept(listener).await;
        assert_eq!(
            peer.args,
            [
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ServerAliveInterval=10",
                "-o",
                "ServerAliveCountMax=3",
                "--",
                "tester@fixture-host",
                "nc",
                "-U",
                r#"$(nc -h </dev/null 2>&1 | grep -q "^[[:space:]]*-N[[:space:]].*EOF" && echo -N)"#,
                r#""$HOME"/'easl state/it'\''s "here".sock'"#,
            ]
        );
        peer.load(&updates, 1).await;
        drop(updates);
        worker.await.unwrap();
    });
}

fn a_relay_that_cannot_start_says_so(_: &TcpListener) {
    within_deadline(async {
        let (_updates, worker) =
            follow(&Relay::command("easl-desktop-test-no-such-relay").unwrap());
        let error = worker.await.unwrap_err();
        assert!(
            matches!(&error, TransportError::Io { action: "start relay", source } if source.kind() == io::ErrorKind::NotFound),
            "{error:?}"
        );
    });
}

/// The viewer's window closing: it drops its updates, then waits for the link to stop before it
/// quits. A relay that runs on after its input ends must still be gone by then.
fn stopping_kills_and_reaps_a_relay_that_ignores_the_end_of_its_input(listener: &TcpListener) {
    within_deadline(async {
        let mut follower = follower(helper(&["--hold"]));
        let (updates, worker) = start(&mut follower);
        let mut peer = Peer::accept(listener).await;
        peer.load_host(&updates, 1).await;
        drop(updates);
        follower.stopped().await;
        assert!(gone(peer.pid), "relay {} outlived its link", peer.pid);
        worker.await;
        peer.expect_gone().await;
    });
}

fn a_new_link_waits_until_the_last_relay_is_reaped_however_late_it_exits(listener: &TcpListener) {
    within_deadline(async {
        let mut follower = follower(helper(&["--linger"]));
        let (updates, worker) = start(&mut follower);
        let mut peer = Peer::accept(listener).await;
        peer.load_host(&updates, 1).await;
        // A reply nobody asked for fails the link, and the host hangs up. The relay runs on for
        // LINGER, and the link gives it that long to exit by itself and say why.
        peer.send(json!({"id": "unasked", "ok": true, "result": {}}))
            .await;
        let last = peer.pid;
        drop(peer);
        let hung_up = Instant::now();

        let (next_updates, next_worker) = start(&mut follower);
        let mut peer = Peer::accept(listener).await;
        let waited = hung_up.elapsed();
        assert!(
            gone(last),
            "relay {last} was not reaped before the next one started"
        );
        assert!(
            waited >= LINGER,
            "the next relay started {waited:?} after the hang-up"
        );
        assert!(matches!(
            updates.recv().await,
            Ok(BoardUpdate::Ended(TransportError::RelayEnded { .. }))
        ));
        worker.await;
        peer.load_host(&next_updates, 2).await;
        drop(next_updates);
        next_worker.await;
        peer.expect_gone().await;
    });
}

fn switching_hosts_reaps_the_old_custom_relay_and_its_helper(listener: &TcpListener) {
    within_deadline(async {
        let mut follower = follower(helper(&["--hold", "--with-helper"]));
        let (updates, worker) = start(&mut follower);
        let mut first = Peer::accept(listener).await;
        first.load_host(&updates, 1).await;
        let old = [first.pid, first.helper.unwrap()];
        assert!(
            old.iter().all(|&pid| !gone(pid)),
            "fixture already exited: {old:?}"
        );

        drop(updates);
        follower.set_link(Link::Relay(helper(&["--with-helper", "--hold"])));
        let (updates, next) = start(&mut follower);
        let mut second = Peer::accept(listener).await;
        assert!(
            gone(old[0]) && helper_stopped(old[1]),
            "replacement started with old relay or helper: {old:?}"
        );
        second.load_host(&updates, 2).await;
        let second = [second.pid, second.helper.unwrap()];
        drop(updates);
        follower.stopped().await;
        assert!(
            gone(second[0]) && helper_stopped(second[1]),
            "quit left a relay or helper: {second:?}"
        );
        worker.await;
        next.await;
    });
}

fn late_relay_helpers_stop_before_switch_retry_and_quit(listener: &TcpListener) {
    within_deadline(async {
        let relay = || helper(&["--helper-on-eof"]);
        let mut follower = follower(relay());
        let (mut updates, mut worker) = start(&mut follower);
        let mut peer = Peer::accept(listener).await;
        for revision in 1..=3 {
            peer.load_host(&updates, revision).await;
            // A link failure closes relay stdin. Only then does the relay fork its helper.
            peer.send(json!({"id": "unasked", "ok": true, "result": {}}))
                .await;
            let late = read(&mut peer.wire).await["late_helper"].as_u64().unwrap() as u32;
            #[cfg(windows)]
            let late_process = open_process(late).expect("late helper is present before teardown");
            let leader = peer.pid;
            let shutdown = Instant::now();
            drop(peer);
            if revision == 1 {
                follower.set_link(Link::Relay(relay()));
            }
            let next = if revision < 3 {
                let (updates, worker) = start(&mut follower);
                Some((updates, worker, Peer::accept(listener).await))
            } else {
                follower.stopped().await;
                None
            };
            assert!(
                shutdown.elapsed() < Duration::from_secs(6),
                "teardown waited for helper"
            );
            assert!(gone(leader), "teardown did not reap relay {leader}");
            #[cfg(windows)]
            let stopped = process_signaled(&late_process);
            #[cfg(not(windows))]
            let stopped = helper_stopped(late);
            assert!(stopped, "teardown left late helper {late} alive");
            let BoardUpdate::Ended(TransportError::RelayEnded { exit, said, .. }) =
                updates.recv().await.unwrap()
            else {
                panic!("lost the relay's exit diagnostic");
            };
            assert_eq!(exit.and_then(|status| status.code()), Some(3));
            assert_eq!(said.as_deref(), Some("relay: the host hung up"));
            worker.await;
            let Some(new) = next else { break };
            (updates, worker, peer) = new;
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn helper_stopped(pid: u32) -> bool {
    gone(pid)
}

#[cfg(target_os = "macos")]
fn helper_stopped(pid: u32) -> bool {
    // Without zombie lookup, Darwin reports ESRCH once a helper is dead, even before launchd reaps it.
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    // SAFETY: the writable buffer matches PROC_PIDTBSDINFO.
    let read = unsafe {
        libc::proc_pidinfo(
            pid as libc::pid_t,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size_of::<libc::proc_bsdinfo>() as libc::c_int,
        )
    };
    read == 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(unix)]
fn gone(pid: u32) -> bool {
    // SAFETY: signal zero only checks whether this process (including a zombie) exists.
    (unsafe { libc::kill(pid as libc::pid_t, 0) }) == -1
        && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(windows)]
fn gone(pid: u32) -> bool {
    match open_process(pid) {
        Ok(process) => process_signaled(&process),
        Err(error) => {
            error.raw_os_error()
                == Some(windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER as i32)
        }
    }
}

#[cfg(windows)]
fn open_process(pid: u32) -> io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};

    // SAFETY: a non-null result is an owned, non-inheritable process handle.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

#[cfg(windows)]
fn process_signaled(process: &std::os::windows::io::OwnedHandle) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject};

    // SAFETY: the owned handle has SYNCHRONIZE access; the zero-time wait does not block.
    (unsafe { WaitForSingleObject(process.as_raw_handle(), 0) }) == WAIT_OBJECT_0
}

/// R pressed again and again before the first replacement starts: every link it replaced before it
/// started never starts.
fn repeated_retries_start_one_replacement(listener: &TcpListener) {
    within_deadline(async {
        let mut follower = follower(helper(&["--hold"]));
        let (updates, first) = start(&mut follower);
        let mut peer = Peer::accept(listener).await;
        peer.load_host(&updates, 1).await;
        let replaced = peer.pid;
        drop(updates);
        let (updates, _host, _answers, second) = follower.connect(launched());
        drop(updates);
        let (updates, _host, _answers, third) = follower.connect(launched());
        drop(updates);
        let (updates, _host, _answers, last) = follower.connect(launched());
        let workers = [second, third, last].map(smol::spawn);

        let mut peer = Peer::accept(listener).await;
        assert!(
            gone(replaced),
            "relay {replaced} was not reaped before its replacement started"
        );
        peer.load_host(&updates, 2).await;
        future::or(
            async {
                listener.accept().await.unwrap();
                panic!("a second replacement started");
            },
            async {
                Timer::after(Duration::from_millis(300)).await;
            },
        )
        .await;
        drop(updates);
        first.await;
        for worker in workers {
            worker.await;
        }
        peer.expect_gone().await;
    });
}

fn question(status: &str, rev: u64) -> Value {
    json!({"id": "obj_a", "type": "question", "frame": {"x": 0, "y": 0, "w": 460, "h": 244},
           "z": 1, "rev": rev, "props": {"question": "Ship it?", "status": status,
           "options": [{"id": "now", "label": "Ship now"}]}})
}

fn ship() -> Answer {
    Answer {
        ask: "obj_a".into(),
        rev: 2,
        option: Some("now".into()),
        note: Some("go".into()),
        confidence: None,
        epoch: 0,
    }
}

impl Peer {
    async fn load_ask(&mut self, updates: &Receiver<BoardUpdate>) {
        self.subscribe().await;
        self.expect_get().await;
        self.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": 4, "objects": [question("open", 2)]
        }}))
        .await;
        assert_eq!(next_scene(updates).await.asks.len(), 1);
    }
}

fn answers_use_the_relays_one_connection_and_leave_no_second_process(listener: &TcpListener) {
    within_deadline(async {
        let (updates, answers, worker) = follow_answering(&helper(&["--hold"]));
        let mut peer = Peer::accept(listener).await;
        peer.load_ask(&updates).await;

        let submitted = smol::spawn(async move { answers.submit(ship()).await });
        let request = read(&mut peer.wire).await;
        assert_eq!(
            request,
            json!({"id": ANSWER_ID, "method": "object.update", "params": {
                "id": "obj_a", "rev": 2,
                "props": {"status": "answered", "answer": {"option": "now", "note": "go"}}
            }})
        );
        peer.send(json!({"id": ANSWER_ID, "ok": true, "result": {"object": {
            "id": "obj_a", "type": "question", "rev": 3, "props": {"status": "answered"}}}}))
            .await;
        assert_eq!(submitted.await.unwrap().rev, 3);
        peer.expect_get().await;
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": BOARD, "root": "/fixture", "revision": 5, "objects": [question("answered", 3)]
        }}))
        .await;
        assert!(next_scene(&updates).await.asks.is_empty());

        // Neither the answer nor the refresh after it started another relay.
        let second = future::or(
            async {
                Peer::accept(listener).await;
                true
            },
            async {
                Timer::after(Duration::from_millis(300)).await;
                false
            },
        )
        .await;
        assert!(!second, "an answer started a second relay");
        drop(updates);
        worker.await.unwrap();
        peer.expect_gone().await;
    });
}

fn an_answer_in_flight_when_the_relay_dies_is_unconfirmed_and_the_relay_reaped(
    listener: &TcpListener,
) {
    within_deadline(async {
        let (updates, answers, worker) = follow_answering(&helper(&[]));
        let mut peer = Peer::accept(listener).await;
        peer.load_ask(&updates).await;
        let submitted = smol::spawn(async move { answers.submit(ship()).await });
        read(&mut peer.wire).await;
        let pid = peer.pid;
        drop(peer);
        assert!(matches!(submitted.await, Err(TransportError::Unconfirmed)));
        let error = worker.await.unwrap_err();
        assert!(
            matches!(&error, TransportError::RelayEnded { .. }),
            "{error:?}"
        );
        assert_reaped(pid).await;
    });
}

fn an_answer_through_a_relay_that_cannot_start_is_unsent(_: &TcpListener) {
    within_deadline(async {
        let (_updates, answers, worker) =
            follow_answering(&Relay::command("easl-desktop-test-no-such-relay").unwrap());
        worker.await.unwrap_err();
        assert!(matches!(
            answers.submit(ship()).await,
            Err(TransportError::Unsent)
        ));
    });
}

/// The board switcher over a relay: discovery, a listing, a switch and an answer to the board
/// picked all go over the one process that the link started, and a retry starts the next only once
/// that one is reaped.
fn a_follower_lists_switches_and_answers_over_one_relay_reaped_before_a_retry(
    listener: &TcpListener,
) {
    within_deadline(async {
        let mut follower = follower(helper(&["--hold"]));
        let (updates, host, _answers, worker) = follower.connect(BoardTarget::Discover);
        let worker = smol::spawn(worker);
        let mut peer = Peer::accept(listener).await;
        peer.subscribe_to(Value::Null).await;
        let boards = json!([
            {"board": "brd_remote", "root": "/r", "open": true, "remote": true},
            {"board": "brd_archived", "root": "/a", "open": true, "archived": true},
            {"board": BOARD, "root": "/work/relay", "open": true, "objects": 0},
            {"board": OTHER, "root": "/work/other", "open": true},
        ]);
        peer.listing(&boards).await;
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(Some(board)) if board.id == BOARD && board.title == "relay"
        ));
        peer.expect_get().await;
        peer.snapshot(1).await;
        assert_eq!(next_scene(&updates).await.revision, 1);

        let listed = smol::spawn({
            let host = host.clone();
            async move { host.list().await }
        });
        peer.listing(&boards).await;
        let other = listed.await.unwrap().pop().unwrap();
        assert_eq!(other.id, OTHER);
        let answers = host.switch(other.clone()).unwrap();
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(Some(board)) if board == other
        ));
        let request = read(&mut peer.wire).await;
        assert_eq!(request["params"], json!({"board": OTHER}));
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": OTHER, "root": "/work/other", "revision": 4, "opening": "o1",
            "objects": [question("open", 2)]
        }}))
        .await;
        let epoch = next_scene(&updates).await.epoch;
        let submitted =
            smol::spawn(async move { answers.submit(Answer { epoch, ..ship() }).await });
        let request = read(&mut peer.wire).await;
        assert_eq!(
            (&request["params"]["board"], &request["params"]["opening"]),
            (&json!(OTHER), &json!("o1"))
        );
        peer.send(json!({"id": ANSWER_ID, "ok": true, "result": {"object": {
            "id": "obj_a", "type": "question", "rev": 3, "props": {"status": "answered"}}}}))
            .await;
        assert_eq!(submitted.await.unwrap().rev, 3);
        let second = future::or(
            async {
                Peer::accept(listener).await;
                true
            },
            async {
                Timer::after(Duration::from_millis(300)).await;
                false
            },
        )
        .await;
        assert!(!second, "the board switcher started a second relay");

        // R: the viewer drops the link's updates and follows the board it shows again.
        let replaced = peer.pid;
        drop(updates);
        let (updates, _host, _answers, next) = follower.connect(BoardTarget::Listed(other));
        let next = smol::spawn(next);
        let mut peer = Peer::accept(listener).await;
        assert!(
            gone(replaced),
            "relay {replaced} was not reaped before its replacement started"
        );
        worker.await;
        peer.subscribe_to(Value::Null).await;
        let request = read(&mut peer.wire).await;
        assert_eq!(request["params"], json!({"board": OTHER}));
        peer.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": OTHER, "root": "/work/other", "revision": 5, "objects": []
        }}))
        .await;
        // A board known as the link starts is not announced as selected.
        assert_eq!(next_scene(&updates).await.revision, 5);
        drop(updates);
        next.await;
        peer.expect_gone().await;
    });
}

fn stroke(epoch: u64, step: u64, action: EditAction) -> Edit {
    Edit {
        epoch,
        viewer: VIEWER.into(),
        step,
        action,
    }
}

fn frame_edit(epoch: u64) -> Edit {
    stroke(
        epoch,
        1,
        EditAction::Frame {
            id: "obj_a".into(),
            rev: 2,
            frame: Frame {
                x: 80.0,
                y: 12.0,
                w: 600.0,
                h: 320.0,
            },
        },
    )
}

fn batch_delete(epoch: u64) -> Edit {
    stroke(
        epoch,
        1,
        EditAction::Batch {
            rev: 4,
            edit: BatchEdit::Delete {
                ids: vec!["obj_a".into(), "obj_b".into()],
            },
        },
    )
}

async fn next_edit(
    updates: &Receiver<BoardUpdate>,
    expected_epoch: u64,
) -> Result<EditOutcome, TransportError> {
    match updates.recv().await.unwrap() {
        BoardUpdate::Edited { epoch, result } => {
            assert_eq!(epoch, expected_epoch);
            result
        }
        other => panic!("expected an edit verdict, got {other:?}"),
    }
}

impl Peer {
    async fn edit_snapshot(&mut self, board: &str, opening: &str, revision: u64, object: Value) {
        self.edit_snapshot_with_objects(board, opening, revision, &[object])
            .await;
    }

    async fn edit_snapshot_with_objects(
        &mut self,
        board: &str,
        opening: &str,
        revision: u64,
        objects: &[Value],
    ) {
        self.send(json!({"id": GET_ID, "ok": true, "result": {
            "board": board, "root": "/fixture", "revision": revision,
            "opening": opening, "objects": objects
        }}))
        .await;
    }

    async fn expect_edit(&mut self, method: &str, params: Value) {
        assert_eq!(
            read(&mut self.wire).await,
            json!({
                "id": EDIT_ID, "method": method, "params": params
            })
        );
    }

    async fn edit_reply(&mut self, result: Value) {
        self.send(json!({"id": EDIT_ID, "ok": true, "result": result}))
            .await;
    }

    async fn refuse(&mut self, id: &str, code: &str) {
        self.send(json!({"id": id, "ok": false, "error": {"code": code, "message": "refused"}}))
            .await;
    }

    async fn board_event(&mut self, event: &str) {
        self.send(json!({"event": event, "board": BOARD})).await;
    }
}

async fn start_editing(
    listener: &TcpListener,
) -> (Receiver<BoardUpdate>, Host, Task<()>, Peer, u64) {
    let mut follower = follower(helper(&[]));
    let (updates, host, _answers, worker) = follower.connect(launched());
    let worker = smol::spawn(worker);
    let mut peer = Peer::accept(listener).await;
    peer.subscribe_to(Value::Null).await;
    peer.expect_get().await;
    peer.edit_snapshot(BOARD, "o1", 4, question("open", 2))
        .await;
    let scene = next_scene(&updates).await;
    assert_eq!(scene.opening.as_deref(), Some("o1"));
    (updates, host, worker, peer, scene.epoch)
}

fn edits_and_replays_refresh_before_reporting_their_verdicts(listener: &TcpListener) {
    within_deadline(async {
        let (updates, host, worker, mut peer, epoch) = start_editing(listener).await;
        let frame = json!({"x": 80.0, "y": 12.0, "w": 600.0, "h": 320.0});
        host.edit(frame_edit(epoch)).unwrap();
        peer.expect_edit(
            "object.update",
            json!({
                "board": BOARD, "opening": "o1", "viewer": VIEWER, "step": 1,
                "id": "obj_a", "rev": 2, "frame": frame, "overlap": "allow"
            }),
        )
        .await;
        let mut moved = question("open", 3);
        moved["frame"] = frame;
        peer.edit_reply(json!({"object": moved})).await;
        peer.expect_get().await;
        peer.edit_snapshot(BOARD, "o1", 5, moved).await;
        let scene = next_scene(&updates).await;
        assert_eq!(scene.objects[0].frame.x, 80.0);
        assert_eq!(scene.objects[0].rev, 3);
        assert_eq!(
            next_edit(&updates, epoch).await.unwrap(),
            EditOutcome::Updated
        );

        host.edit(stroke(epoch, 2, EditAction::Undo)).unwrap();
        peer.expect_edit(
            "board.undo",
            json!({"board": BOARD, "viewer": VIEWER, "step": 2}),
        )
        .await;
        let reverted = question("open", 4);
        peer.edit_reply(json!({
            "step": 1, "changed": [reverted], "deleted": [], "kept": ["obj_a"], "pushed": true
        }))
        .await;
        peer.expect_get().await;
        peer.edit_snapshot(BOARD, "o1", 6, reverted).await;
        assert_eq!(next_scene(&updates).await.objects[0].frame.x, 0.0);
        assert_eq!(
            next_edit(&updates, epoch).await.unwrap(),
            EditOutcome::Replayed {
                step: Some(1),
                pushed: true,
                retired: false,
                kept: true,
            }
        );

        host.edit(stroke(epoch, 1, EditAction::Redo)).unwrap();
        peer.expect_edit(
            "board.redo",
            json!({"board": BOARD, "viewer": VIEWER, "step": 1}),
        )
        .await;
        let mut redone = question("open", 5);
        redone["frame"]["x"] = json!(80.0);
        peer.edit_reply(json!({
            "step": 1, "changed": [redone], "deleted": [], "kept": [], "pushed": true
        }))
        .await;
        peer.expect_get().await;
        peer.edit_snapshot(BOARD, "o1", 7, redone).await;
        assert_eq!(next_scene(&updates).await.objects[0].frame.x, 80.0);
        assert_eq!(
            next_edit(&updates, epoch).await.unwrap(),
            EditOutcome::Replayed {
                step: Some(1),
                pushed: true,
                retired: false,
                kept: false
            }
        );

        for (retired, step, result) in [
            (
                true,
                Some(1),
                json!({
                    "step": 1, "changed": [], "deleted": [], "kept": [], "pushed": false, "retired": true
                }),
            ),
            (
                false,
                None,
                json!({"changed": [], "deleted": [], "kept": [], "pushed": false}),
            ),
        ] {
            host.edit(stroke(epoch, 1, EditAction::Redo)).unwrap();
            peer.expect_edit(
                "board.redo",
                json!({"board": BOARD, "viewer": VIEWER, "step": 1}),
            )
            .await;
            peer.edit_reply(result).await;
            assert_eq!(
                next_edit(&updates, epoch).await.unwrap(),
                EditOutcome::Replayed {
                    step,
                    pushed: false,
                    retired,
                    kept: false,
                }
            );
        }

        host.edit(stroke(epoch, 1, EditAction::Undo)).unwrap();
        peer.expect_edit(
            "board.undo",
            json!({"board": BOARD, "viewer": VIEWER, "step": 1}),
        )
        .await;
        peer.edit_reply(json!({"step": 1, "changed": [], "deleted": [], "kept": []}))
            .await;
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Unconfirmed)
        ));
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Ended(_)
        ));
        worker.await;
        peer.expect_gone().await;
    });
}

fn notes_are_created_saved_and_deleted_as_viewer_steps(listener: &TcpListener) {
    within_deadline(async {
        let (updates, host, worker, mut peer, epoch) = start_editing(listener).await;
        let frame = json!({"x": 360.0, "y": 220.0, "w": 280.0, "h": 160.0});
        let note = |rev: u64, markdown: &str| {
            json!({
                "id": "obj_n", "type": "note", "z": 3, "rev": rev, "frame": frame,
                "props": {"markdown": markdown}
            })
        };
        let create = EditAction::CreateNote {
            frame: Frame {
                x: 360.0,
                y: 220.0,
                w: 280.0,
                h: 160.0,
            },
            title: String::new(),
            markdown: "hi".into(),
        };
        host.edit(stroke(epoch, 1, create)).unwrap();
        peer.expect_edit(
            "object.create",
            json!({
                "board": BOARD, "opening": "o1", "viewer": VIEWER, "step": 1, "type": "note",
                "props": {"markdown": "hi"}, "frame": frame
            }),
        )
        .await;
        peer.edit_reply(json!({"object": note(1, "hi")})).await;
        peer.expect_get().await;
        peer.edit_snapshot(BOARD, "o1", 5, note(1, "hi")).await;
        assert_eq!(next_scene(&updates).await.objects[0].id, "obj_n");
        assert_eq!(
            next_edit(&updates, epoch).await.unwrap(),
            EditOutcome::Created("obj_n".into())
        );

        let save = EditAction::Note {
            id: "obj_n".into(),
            rev: 1,
            title: Some(String::new()),
            markdown: Some("hi!".into()),
        };
        host.edit(stroke(epoch, 2, save)).unwrap();
        peer.expect_edit(
            "object.update",
            json!({
                "board": BOARD, "opening": "o1", "viewer": VIEWER, "step": 2,
                "id": "obj_n", "rev": 1, "props": {"title": null, "markdown": "hi!"}
            }),
        )
        .await;
        peer.edit_reply(json!({"object": note(2, "hi!")})).await;
        peer.expect_get().await;
        peer.edit_snapshot(BOARD, "o1", 6, note(2, "hi!")).await;
        assert_eq!(next_scene(&updates).await.objects[0].rev, 2);
        assert_eq!(
            next_edit(&updates, epoch).await.unwrap(),
            EditOutcome::Updated
        );

        let delete = EditAction::Delete { id: "obj_n".into() };
        host.edit(stroke(epoch, 3, delete)).unwrap();
        peer.expect_edit(
            "object.delete",
            json!({"board": BOARD, "opening": "o1", "id": "obj_n", "viewer": VIEWER, "step": 3}),
        )
        .await;
        peer.edit_reply(json!({})).await;
        peer.expect_get().await;
        peer.edit_snapshot(BOARD, "o1", 7, question("open", 2))
            .await;
        assert_eq!(next_scene(&updates).await.objects[0].id, "obj_a");
        assert_eq!(
            next_edit(&updates, epoch).await.unwrap(),
            EditOutcome::Deleted
        );

        drop(updates);
        worker.await;
        peer.expect_gone().await;
    });
}

fn drawings_use_v2_creation_and_replay_through_the_live_link(listener: &TcpListener) {
    within_deadline(async {
        let (updates, host, worker, mut peer, epoch) = start_editing(listener).await;
        let bounds = |x, y, w, h| json!({"x": x, "y": y, "w": w, "h": h});
        let rect = bounds(-40.25, 10.5, 80.0, 24.0);
        let point = |point| ArrowEndpoint::Point { point };
        let object = |id: &str| ArrowEndpoint::Object { object: id.into() };
        let text = "Heading \"A\"\nRésumé";
        let style = |color, fill| DrawingStyle { color, fill };
        let default = DrawingStyle::default();
        let cases = [
            (
                "obj_rect",
                Drawing::Rect,
                default,
                "shape",
                json!({"kind": "rect"}),
                rect.clone(),
                None,
            ),
            (
                "obj_ellipse",
                Drawing::Ellipse,
                style(DrawingColor::Blue, Fill::Semi),
                "shape",
                json!({"kind": "ellipse", "color": "blue", "fill": "semi"}),
                bounds(100.0, 10.5, 80.0, 24.0),
                None,
            ),
            (
                "obj_text",
                Drawing::Text(text.into()),
                style(DrawingColor::Red, Fill::Solid),
                "shape",
                json!({"kind": "text", "color": "red", "text": text}),
                bounds(-40.25, 90.0, 180.0, 56.0),
                None,
            ),
            (
                "obj_free",
                Drawing::Arrow {
                    from: point([-96.5, -24.25]),
                    to: point([-64.0, -8.0]),
                },
                style(DrawingColor::Hex(0xaabbcc), Fill::Solid),
                "arrow",
                json!({
                    "from": {"point": [-96.5, -24.25]}, "to": {"point": [-64.0, -8.0]},
                    "route": "straight", "color": "#aabbcc"
                }),
                bounds(-96.5, -24.25, 32.5, 16.25),
                None,
            ),
            (
                "obj_bound",
                Drawing::Arrow {
                    from: object("obj_rect"),
                    to: object("obj_ellipse"),
                },
                default,
                "arrow",
                json!({
                    "from": {"object": "obj_rect"}, "to": {"object": "obj_ellipse"},
                    "route": "straight"
                }),
                bounds(-0.25, 22.5, 140.25, 1.0),
                Some(bounds(39.75, 22.5, 60.25, 0.0)),
            ),
            (
                "obj_ink",
                Drawing::Stroke(vec![[0., 2.], [20., 5.]].into()),
                style(DrawingColor::Green, Fill::Solid),
                "shape",
                json!({"kind": "ink", "color": "green", "points": [[0., 2.], [20., 5.]]}),
                bounds(80.0, 96.0, 20.0, 5.0),
                None,
            ),
            (
                "obj_mixed",
                Drawing::Arrow {
                    from: object("obj_rect"),
                    to: point([-0.25, 75.0]),
                },
                style(DrawingColor::Grey, Fill::None),
                "arrow",
                json!({
                    "from": {"object": "obj_rect"}, "to": {"point": [-0.25, 75.0]},
                    "route": "straight", "color": "grey"
                }),
                bounds(-0.25, 22.5, 1.0, 52.5),
                Some(bounds(-0.25, 34.5, 0.0, 40.5)),
            ),
        ];
        let create = |drawing, style, frame: &Value| EditAction::CreateDrawing {
            frame: serde_json::from_value(frame.clone()).unwrap(),
            drawing,
            style,
        };
        let params = |step, kind: &str, props: &Value, frame: &Value| {
            json!({
                "board": BOARD, "opening": "o1", "viewer": VIEWER, "step": step,
                "type": kind, "props": props, "frame": frame
            })
        };
        let mut objects = vec![question("open", 2)];
        let mut revision = 4;
        let last_step = cases.len() as u64;
        for (index, (id, drawing, style, kind, props, frame, routed)) in cases.into_iter().enumerate() {
            let step = index as u64 + 1;
            host.edit(stroke(epoch, step, create(drawing, style, &frame)))
                .unwrap();
            peer.expect_edit("object.create", params(step, kind, &props, &frame))
                .await;

            let reported = routed.unwrap_or(frame);
            let created = json!({
                "id": id, "type": kind, "z": step + 1, "rev": 1,
                "frame": reported, "props": props
            });
            peer.edit_reply(json!({"object": created})).await;
            peer.expect_get().await;
            objects.push(created);
            revision += 1;
            peer.edit_snapshot_with_objects(BOARD, "o1", revision, &objects)
                .await;
            let scene = next_scene(&updates).await;
            assert_eq!(
                scene.object(id).unwrap().frame,
                serde_json::from_value::<Frame>(reported).unwrap()
            );
            assert_eq!(
                next_edit(&updates, epoch).await.unwrap(),
                EditOutcome::Created(id.into())
            );
        }

        let replayed = EditOutcome::Replayed {
            step: Some(last_step),
            pushed: true,
            retired: false,
            kept: false,
        };
        host.edit(stroke(epoch, last_step, EditAction::Undo))
            .unwrap();
        peer.expect_edit(
            "board.undo",
            json!({"board": BOARD, "viewer": VIEWER, "step": last_step}),
        )
        .await;
        let mixed = objects.pop().unwrap();
        peer.edit_reply(json!({
            "step": last_step, "changed": [], "deleted": ["obj_mixed"], "kept": [], "pushed": true
        }))
        .await;
        peer.expect_get().await;
        objects[0] = question("open", 3);
        revision += 2;
        peer.edit_snapshot_with_objects(BOARD, "o1", revision, &objects)
            .await;
        let scene = next_scene(&updates).await;
        assert!(scene.object("obj_mixed").is_none());
        assert!(scene.object("obj_bound").is_some());
        assert_eq!(scene.object("obj_a").unwrap().rev, 3);
        assert_eq!(next_edit(&updates, epoch).await.unwrap(), replayed);

        host.edit(stroke(epoch, last_step, EditAction::Redo))
            .unwrap();
        peer.expect_edit(
            "board.redo",
            json!({"board": BOARD, "viewer": VIEWER, "step": last_step}),
        )
        .await;
        peer.edit_reply(json!({
            "step": last_step, "changed": [mixed], "deleted": [], "kept": [], "pushed": true
        }))
        .await;
        peer.expect_get().await;
        objects.push(mixed);
        revision += 1;
        peer.edit_snapshot_with_objects(BOARD, "o1", revision, &objects)
            .await;
        let scene = next_scene(&updates).await;
        assert_eq!(
            scene.object("obj_mixed").unwrap().arrow().unwrap().path(),
            &[[-0.25, 34.5], [-0.25, 75.0]]
        );
        assert_eq!(scene.object("obj_a").unwrap().rev, 3);
        assert_eq!(next_edit(&updates, epoch).await.unwrap(), replayed);

        let solid = style(DrawingColor::Violet, Fill::Solid);
        host.edit(stroke(epoch, last_step + 1, create(Drawing::Rect, solid, &rect)))
            .unwrap();
        peer.expect_edit(
            "object.create",
            params(
                last_step + 1,
                "shape",
                &json!({"kind": "rect", "color": "violet", "fill": "solid"}),
                &rect,
            ),
        )
        .await;
        peer.refuse(EDIT_ID, "conflict").await;
        peer.expect_get().await;
        peer.edit_snapshot_with_objects(BOARD, "o2", 1, &objects)
            .await;
        let reopened = next_scene(&updates).await;
        assert_ne!(reopened.epoch, epoch);
        assert_eq!(reopened.opening.as_deref(), Some("o2"));
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Server { code, .. }) if code == "conflict"
        ));
        host.edit(stroke(epoch, last_step + 2, create(Drawing::Rect, default, &rect)))
            .unwrap();
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Unsent)
        ));

        drop(updates);
        worker.await;
        peer.expect_gone().await;
    });
}

fn group_titles_and_shape_text_are_saved_as_viewer_steps(listener: &TcpListener) {
    within_deadline(async {
        let (updates, host, worker, mut peer, epoch) = start_editing(listener).await;
        let frame = json!({"x": 10.0, "y": 20.0, "w": 120.0, "h": 60.0});
        // A title and a text, and an empty text, which removes the shape's.
        let labels = [
            (
                "obj_g",
                "group",
                "title",
                "Plans",
                json!({"members": [], "title": "Plans"}),
            ),
            (
                "obj_s",
                "shape",
                "text",
                "Box",
                json!({"kind": "rect", "text": "Box"}),
            ),
            ("obj_s", "shape", "text", "", json!({"kind": "rect"})),
        ];
        for (step, (id, kind, prop, text, props)) in (1..).zip(labels) {
            let save = EditAction::Label {
                id: id.into(),
                rev: step,
                prop,
                text: text.into(),
            };
            host.edit(stroke(epoch, step, save)).unwrap();
            let written = if text.is_empty() {
                Value::Null
            } else {
                json!(text)
            };
            peer.expect_edit(
                "object.update",
                json!({
                    "board": BOARD, "opening": "o1", "viewer": VIEWER, "step": step,
                    "id": id, "rev": step, "props": {prop: written}
                }),
            )
            .await;
            let object = json!({
                "id": id, "type": kind, "z": 1, "rev": step + 1, "frame": frame, "props": props
            });
            peer.edit_reply(json!({"object": object})).await;
            peer.expect_get().await;
            peer.edit_snapshot(BOARD, "o1", 4 + step, object).await;
            assert_eq!(next_scene(&updates).await.objects[0].rev, step + 1);
            assert_eq!(
                next_edit(&updates, epoch).await.unwrap(),
                EditOutcome::Updated
            );
        }

        drop(updates);
        worker.await;
        peer.expect_gone().await;
    });
}

fn batch_gestures_name_one_step_and_refresh_before_their_verdicts(listener: &TcpListener) {
    within_deadline(async {
        let (updates, host, worker, mut peer, epoch) = start_editing(listener).await;
        let ids = || vec!["obj_a".into(), "obj_b".into()];
        let frame = json!({"x": 80.0, "y": 12.0, "w": 280.0, "h": 160.0});
        let group = json!({
            "id": "obj_g", "type": "group", "rev": 1, "frame": frame, "z": 1,
            "props": {"title": "Group", "members": ids()}
        });
        let moved = json!({"obj_a": frame, "obj_b": frame});
        let gestures = [
            (
                BatchEdit::Move {
                    ids: ids(),
                    dx: 14.,
                    dy: -8.,
                },
                json!([{"method": "layout.translate", "params": {"ids": ids(), "dx": 14., "dy": -8.}}]),
                json!([{"frames": moved}]),
                EditOutcome::Updated,
            ),
            (
                BatchEdit::Arrange { moves: vec![("obj_a".into(), [14., 0.]), ("obj_b".into(), [-8., 0.])] },
                json!([
                    {"method": "layout.translate", "params": {"ids": ["obj_a"], "dx": 14., "dy": 0.}},
                    {"method": "layout.translate", "params": {"ids": ["obj_b"], "dx": -8., "dy": 0.}}
                ]),
                json!([{"frames": {"obj_a": frame}}, {"frames": {"obj_b": frame}}]),
                EditOutcome::Updated,
            ),
            (
                BatchEdit::Group { members: ids() },
                json!([{"method": "object.create", "params": {
                    "type": "group", "props": {"title": "Group", "members": ids()}
                }}]),
                json!([{"object": group}]),
                EditOutcome::Created("obj_g".into()),
            ),
            (
                BatchEdit::Delete {
                    ids: vec!["obj_g".into()],
                },
                json!([{"method": "object.delete", "params": {"id": "obj_g"}}]),
                json!([{}]),
                EditOutcome::Deleted,
            ),
            (
                BatchEdit::Delete { ids: ids() },
                json!([
                    {"method": "object.delete", "params": {"id": "obj_a"}},
                    {"method": "object.delete", "params": {"id": "obj_b"}}
                ]),
                json!([{}, {}]),
                EditOutcome::Deleted,
            ),
        ];
        for (i, (edit, ops, results, outcome)) in gestures.into_iter().enumerate() {
            let step = i as u64 + 1;
            let rev = step + 3;
            host.edit(stroke(epoch, step, EditAction::Batch { rev, edit }))
                .unwrap();
            peer.expect_edit(
                "object.batch",
                json!({
                    "board": BOARD, "opening": "o1", "viewer": VIEWER, "step": step,
                    "rev": rev, "ops": ops
                }),
            )
            .await;
            peer.edit_reply(json!({"results": results, "revision": rev + 1}))
                .await;
            peer.expect_get().await;
            peer.edit_snapshot(BOARD, "o1", rev + 1, question("open", rev + 1))
                .await;
            assert_eq!(next_scene(&updates).await.revision, rev + 1);
            assert_eq!(next_edit(&updates, epoch).await.unwrap(), outcome);
        }

        host.edit(batch_delete(epoch)).unwrap();
        let request = read(&mut peer.wire).await;
        assert_eq!(request["method"], "object.batch");
        assert_eq!(request["params"]["opening"], "o1");
        assert_eq!(request["params"]["rev"], 4);
        peer.refuse(EDIT_ID, "conflict").await;
        peer.expect_get().await;
        peer.edit_snapshot(BOARD, "o2", 1, question("open", 2))
            .await;
        assert_ne!(next_scene(&updates).await.epoch, epoch);
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Server { code, .. }) if code == "conflict"
        ));
        host.edit(batch_delete(epoch)).unwrap();
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Unsent)
        ));

        drop(updates);
        worker.await;
        peer.expect_gone().await;
    });
}

/// easld closed and reopened the board while a new note was on its way: the create named the
/// opening it was composed in, so the host refused it, and the viewer read the reopened board
/// before saying so. The same save from the old opening never goes; saved again in the new one,
/// the note goes with the opening the viewer now shows.
fn a_refused_create_names_its_opening_and_saves_again_in_the_reopened_one(listener: &TcpListener) {
    within_deadline(async {
        let (updates, host, worker, mut peer, epoch) = start_editing(listener).await;
        let frame = json!({"x": 360.0, "y": 220.0, "w": 280.0, "h": 160.0});
        let props = json!({"title": "Groceries", "markdown": "eggs"});
        let create = |epoch: u64, step: u64| {
            stroke(
                epoch,
                step,
                EditAction::CreateNote {
                    frame: Frame {
                        x: 360.0,
                        y: 220.0,
                        w: 280.0,
                        h: 160.0,
                    },
                    title: "Groceries".into(),
                    markdown: "eggs".into(),
                },
            )
        };
        let params = |opening: &str, step: u64| {
            json!({
                "board": BOARD, "opening": opening, "viewer": VIEWER, "step": step,
                "type": "note", "props": props, "frame": frame
            })
        };

        host.edit(create(epoch, 1)).unwrap();
        peer.expect_edit("object.create", params("o1", 1)).await;
        peer.refuse(EDIT_ID, "conflict").await;
        peer.expect_get().await;
        peer.edit_snapshot(BOARD, "o2", 1, question("open", 2))
            .await;
        let reopened = next_scene(&updates).await;
        assert_ne!(reopened.epoch, epoch);
        assert_eq!(reopened.opening.as_deref(), Some("o2"));
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Server { code, .. }) if code == "conflict"
        ));

        host.edit(create(epoch, 2)).unwrap();
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Unsent)
        ));

        host.edit(create(reopened.epoch, 2)).unwrap();
        peer.expect_edit("object.create", params("o2", 2)).await;
        let note = json!({
            "id": "obj_n", "type": "note", "z": 3, "rev": 1, "frame": frame, "props": props
        });
        peer.edit_reply(json!({"object": note})).await;
        peer.expect_get().await;
        peer.edit_snapshot(BOARD, "o2", 2, note).await;
        assert_eq!(next_scene(&updates).await.objects[0].id, "obj_n");
        assert_eq!(
            next_edit(&updates, reopened.epoch).await.unwrap(),
            EditOutcome::Created("obj_n".into())
        );

        drop(updates);
        worker.await;
        peer.expect_gone().await;
    });
}

fn refused_edits_refresh_and_unavailable_edits_stay_unsent(listener: &TcpListener) {
    within_deadline(async {
        let (updates, host, worker, mut peer, epoch) = start_editing(listener).await;
        host.edit(frame_edit(epoch)).unwrap();
        assert_eq!(read(&mut peer.wire).await["method"], "object.update");
        peer.refuse(EDIT_ID, "conflict").await;
        peer.expect_get().await;
        peer.edit_snapshot(BOARD, "o1", 5, question("open", 3))
            .await;
        assert_eq!(next_scene(&updates).await.objects[0].rev, 3);
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Server { code, .. }) if code == "conflict"
        ));

        host.edit(stroke(epoch, 1, EditAction::Undo)).unwrap();
        assert_eq!(read(&mut peer.wire).await["method"], "board.undo");
        peer.refuse(EDIT_ID, "not_found").await;
        peer.expect_get().await;
        host.edit(frame_edit(epoch)).unwrap();
        peer.refuse(GET_ID, "conflict").await;
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Unavailable(_)
        ));
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Server { code, .. }) if code == "not_found"
        ));

        // A queued replay cannot survive a conflicting read's revalidation of the same epoch.
        peer.expect_get().await;
        host.edit(stroke(epoch, 1, EditAction::Redo)).unwrap();
        peer.edit_snapshot(BOARD, "o1", 5, question("open", 3))
            .await;
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Unsent)
        ));
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Unsent)
        ));
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Revalidated
        ));

        drop(updates);
        worker.await;
        peer.expect_gone().await;
    });
}

fn opening_replacement_and_switch_retire_queued_edits(listener: &TcpListener) {
    within_deadline(async {
        let (updates, host, worker, mut peer, epoch) = start_editing(listener).await;
        peer.board_event("object.updated").await;
        peer.expect_get().await;
        host.edit(frame_edit(epoch)).unwrap();
        peer.edit_snapshot(BOARD, "o2", 1, question("open", 2))
            .await;
        let reopened = next_scene(&updates).await;
        assert_ne!(reopened.epoch, epoch);
        assert_eq!(reopened.opening.as_deref(), Some("o2"));
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Unsent)
        ));

        peer.board_event("object.updated").await;
        peer.expect_get().await;
        host.edit(stroke(reopened.epoch, 1, EditAction::Undo))
            .unwrap();
        host.switch(OpenBoard {
            id: OTHER.into(),
            title: "Other".into(),
            objects: None,
        })
        .unwrap();
        peer.edit_snapshot(BOARD, "o2", 1, question("open", 2))
            .await;
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Selected(Some(board)) if board.id == OTHER
        ));
        let request = read(&mut peer.wire).await;
        assert_eq!(request["method"], "board.get");
        assert_eq!(request["params"], json!({"board": OTHER}));
        peer.edit_snapshot(OTHER, "o3", 1, question("open", 2))
            .await;
        let switched = next_scene(&updates).await;
        assert_eq!(switched.board, OTHER);
        assert_ne!(switched.epoch, reopened.epoch);
        assert!(matches!(
            next_edit(&updates, reopened.epoch).await,
            Err(TransportError::Unsent)
        ));

        drop(updates);
        worker.await;
        peer.expect_gone().await;
    });
}

fn an_in_flight_edit_is_reported_after_the_reopened_board(listener: &TcpListener) {
    within_deadline(async {
        let (updates, host, worker, mut peer, epoch) = start_editing(listener).await;
        host.edit(frame_edit(epoch)).unwrap();
        assert_eq!(read(&mut peer.wire).await["method"], "object.update");
        peer.board_event("board.closed").await;
        peer.board_event("board.opened").await;
        peer.edit_reply(json!({"object": question("open", 3)}))
            .await;
        assert!(matches!(updates.recv().await.unwrap(), BoardUpdate::Closed));
        peer.expect_get().await;
        peer.edit_snapshot(BOARD, "o2", 1, question("open", 2))
            .await;
        let reopened = next_scene(&updates).await;
        assert_ne!(reopened.epoch, epoch);
        assert_eq!(reopened.opening.as_deref(), Some("o2"));
        assert_eq!(
            next_edit(&updates, epoch).await.unwrap(),
            EditOutcome::Updated
        );

        drop(updates);
        worker.await;
        peer.expect_gone().await;
    });
}

fn a_disconnected_edit_is_unconfirmed_and_queued_edits_unsent(listener: &TcpListener) {
    within_deadline(async {
        let (updates, host, worker, mut peer, epoch) = start_editing(listener).await;
        host.edit(batch_delete(epoch)).unwrap();
        assert_eq!(read(&mut peer.wire).await["method"], "object.batch");
        host.edit(stroke(epoch, 1, EditAction::Undo)).unwrap();
        let pid = peer.pid;
        drop(peer);
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Unconfirmed)
        ));
        assert!(matches!(
            next_edit(&updates, epoch).await,
            Err(TransportError::Unsent)
        ));
        assert!(matches!(
            updates.recv().await.unwrap(),
            BoardUpdate::Ended(_)
        ));
        assert!(matches!(
            host.edit(frame_edit(epoch)),
            Err(TransportError::Unsent)
        ));
        worker.await;
        assert_reaped(pid).await;
    });
}

fn edits_require_a_named_opening(listener: &TcpListener) {
    within_deadline(async {
        let mut follower = follower(helper(&[]));
        let (updates, host, _answers, worker) = follower.connect(launched());
        let worker = smol::spawn(worker);
        let mut peer = Peer::accept(listener).await;
        peer.load_host(&updates, 4).await;
        host.edit(frame_edit(0)).unwrap();
        host.edit(stroke(0, 1, EditAction::Undo)).unwrap();
        for _ in 0..2 {
            assert!(matches!(
                next_edit(&updates, 0).await,
                Err(TransportError::Unscoped)
            ));
        }
        drop(updates);
        worker.await;
        peer.expect_gone().await;
    });
}
