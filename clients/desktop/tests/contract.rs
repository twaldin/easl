use easl_desktop::{
    BoardSnapshot, Camera, Frame, Kind, Scene, TransportError, decode_reply, read_reply,
};
use serde_json::{Value, json};
use std::{
    io::{self, BufReader, Read},
    path::Path,
};

const BOARD: &str = "brd_fixture";

fn object(id: &str, kind: &str, z: f64, props: Value) -> Value {
    json!({
        "id": id,
        "type": kind,
        "frame": {"x": -20, "y": 0, "w": 100, "h": 80},
        "z": z,
        "rev": 9,
        "createdAt": 798085300.75,
        "updatedAt": 798085301.5,
        "props": props,
    })
}

fn reply(objects: Vec<Value>) -> Value {
    json!({
        "id": "easl-viewer-board",
        "ok": true,
        "result": {
            "board": BOARD,
            "root": "/board/root",
            "revision": 9_007_199_254_740_993_u64,
            "objects": objects,
        },
    })
}

fn decode(value: Value) -> Result<BoardSnapshot, TransportError> {
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    decode_reply(line.as_slice(), BOARD)
}

#[test]
fn decodes_legacy_timestamps_and_extra_fields_without_interpreting_previews() {
    let markdown = "![picture](https://example.invalid/a)\n```ts file=private.ts\n```";
    let mut note = object(
        "obj_note",
        "note",
        2.0,
        json!({"title": "Look here", "markdown": markdown}),
    );
    note["parent"] = json!("obj_parent");
    note["expires"] = json!("2025-08-03T12:34:56Z");
    let code = object(
        "obj_code",
        "code",
        4.0,
        json!({"path": "src/main.rs", "title": "not a code prop", "history": "(3 locations, use object.get)"}),
    );
    let terminal = object(
        "obj_shell",
        "terminal",
        5.0,
        json!({"name": "local", "command": ["bash", "-l"], "cwd": "/board/root"}),
    );
    let unknown = object(
        "obj_unknown",
        "future-kind",
        6.0,
        json!({"title": {"text": "future title shape"}, "markdown": "private"}),
    );
    let html = object(
        "obj_html",
        "html",
        7.0,
        json!({"title": "Panel", "html": "<script>no()</script>"}),
    );
    let mut response = reply(vec![note, code, terminal, unknown, html]);
    response["result"]["attention"] = json!([{"future": {"payload": [42]}}]);
    response["future"] = json!(true);
    let snapshot = decode(response).unwrap();

    assert_eq!(snapshot.board, BOARD);
    assert_eq!(snapshot.root, "/board/root");
    assert!(!snapshot.closed);
    assert_eq!(snapshot.revision, 9_007_199_254_740_993);
    let [note, code, terminal, unknown, html] = snapshot.objects.as_slice() else {
        panic!("expected the complete manifest");
    };
    assert_eq!(note.parent.as_deref(), Some("obj_parent"));
    assert_eq!(note.rev, 9);
    assert_eq!(note.title(), "Look here");
    assert_eq!(note.preview(), Some(markdown));
    assert_eq!(code.title(), "src/main.rs");
    assert_eq!(code.preview(), None);
    assert_eq!(terminal.title(), "local");
    assert_eq!(terminal.preview(), Some("bash -l"));
    assert!(matches!(&unknown.kind, Kind::Unknown(value) if value == "future-kind"));
    assert_eq!(unknown.kind.as_str(), "future-kind");
    assert_eq!(unknown.title(), "future-kind");
    assert_eq!(unknown.preview(), None);
    assert_eq!(html.title(), "Panel");
    assert_eq!(html.preview(), None);
}

#[test]
fn scene_matches_stack_order_and_preserves_host_frames_and_membership() {
    let group_a = object(
        "obj_groupA",
        "group",
        500.0,
        json!({"title": "First", "members": ["obj_gone"]}),
    );
    let group_b = object("obj_groupB", "group", -500.0, json!({"title": "Second"}));
    let mut child = object("obj_child", "terminal", -10.0, json!({"archived": true}));
    child["parent"] = json!("obj_groupB");
    let unarchived = object(
        "obj_ended",
        "question",
        0.0,
        json!({"question": "Already answered?", "status": "answered", "archived": false, "archiveAfter": 0}),
    );
    let expired = object(
        "obj_expired",
        "question",
        -0.0,
        json!({"question": "Expired?", "status": "expired"}),
    );
    let archived = object(
        "obj_gone",
        "question",
        0.0,
        json!({"question": "Hidden?", "archived": true}),
    );
    let mut arrow = object("obj_arrow", "arrow", 10.0, json!({}));
    arrow["frame"]["h"] = json!(0);
    let mut ink = object("obj_ink", "shape", 11.0, json!({"kind": "ink"}));
    ink["frame"]["w"] = json!(0);
    let mut empty = object("obj_empty", "note", 12.0, json!({}));
    empty["frame"]["w"] = json!(0);
    let mut response = reply(vec![
        group_b, archived, expired, empty, arrow, unarchived, child, ink, group_a,
    ]);
    response["result"]["closed"] = json!(true);
    let snapshot = decode(response).unwrap();
    assert_eq!(
        snapshot
            .objects
            .iter()
            .find(|item| item.id == "obj_empty")
            .unwrap()
            .frame
            .w,
        0.0
    );

    let scene = Scene::from_snapshot(snapshot);
    let ids: Vec<_> = scene.objects.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "obj_groupA",
            "obj_groupB",
            "obj_child",
            "obj_ended",
            "obj_expired",
            "obj_arrow",
            "obj_ink"
        ]
    );
    assert_eq!(scene.board, BOARD);
    assert_eq!(scene.root, "/board/root");
    assert_eq!(scene.revision, 9_007_199_254_740_993);
    assert!(scene.closed);
    assert_eq!(
        scene.objects[0].frame,
        Frame {
            x: -20.0,
            y: 0.0,
            w: 100.0,
            h: 80.0
        }
    );
    assert_eq!(scene.objects[2].parent.as_deref(), Some("obj_groupB"));
    assert_eq!(scene.objects[3].preview(), Some("Already answered?"));
    assert_eq!(scene.objects[5].frame.h, 0.0);
    assert_eq!(scene.objects[6].frame.w, 0.0);
    assert!(
        scene.objects[5]
            .drawable_frame()
            .unwrap()
            .contains([0.0, 0.0])
    );
    assert!(
        scene.objects[6]
            .drawable_frame()
            .unwrap()
            .contains([-20.0, 1.0])
    );
}

#[test]
fn rejects_malformed_consumed_fields_and_frames() {
    for frame in [
        json!({"x": 0, "y": 0, "w": 10}),
        json!({"x": "+inf", "y": 0, "w": 10, "h": 10}),
        json!({"x": 0, "y": 0, "w": -1, "h": 10}),
        json!({"x": 1e308, "y": 0, "w": 1e308, "h": 10}),
        json!({"x": 0, "y": 0, "w": 1e40, "h": 10}),
        json!([0, 0, 10, 10]),
    ] {
        let mut note = object("obj_note", "note", 0.0, json!({}));
        note["frame"] = frame;
        assert!(matches!(
            decode(reply(vec![note])),
            Err(TransportError::Json(_))
        ));
    }
    let mut response = reply(vec![]);
    response["result"]["revision"] = json!(-1);
    assert!(matches!(decode(response), Err(TransportError::Json(_))));

    for props in [json!([]), json!(null), json!({"archived": "true"})] {
        let question = object("obj_ask", "question", 0.0, props);
        assert!(matches!(
            decode(reply(vec![question])),
            Err(TransportError::Json(_))
        ));
    }

    let note = object("obj_duplicate", "note", 0.0, json!({}));
    assert!(matches!(
        decode(reply(vec![note.clone(), note])),
        Err(TransportError::InvalidReply(_))
    ));
}

#[test]
fn checks_reply_and_board_identity_and_preserves_server_errors() {
    let mut other_id = reply(vec![]);
    other_id["id"] = json!("wrong-request");
    assert!(matches!(decode(other_id), Err(TransportError::WrongId(id)) if id == "wrong-request"));

    let mut other_board = reply(vec![]);
    other_board["result"]["board"] = json!("brd_other");
    assert!(
        matches!(decode(other_board), Err(TransportError::WrongBoard { expected, received }) if expected == BOARD && received == "brd_other")
    );

    let error = json!({
        "id": "easl-viewer-board",
        "ok": false,
        "error": {"code": "not_found", "message": "board is closed", "data": {"retry": false}},
    });
    let err = decode(error).unwrap_err();
    let report = err.to_string();
    assert!(report.contains("not_found") && report.contains("board is closed"));
    assert!(
        matches!(err, TransportError::Server { code, message } if code == "not_found" && message == "board is closed")
    );

    let mut mixed = reply(vec![]);
    mixed["error"] = json!({"code": "conflict", "message": "impossible"});
    assert!(matches!(
        decode(mixed),
        Err(TransportError::InvalidReply(_))
    ));
}

#[test]
fn bounds_reply_framing_and_reports_a_stalled_read() {
    assert!(matches!(
        decode_reply(&b""[..], BOARD),
        Err(TransportError::InvalidReply(_))
    ));
    assert!(matches!(
        decode_reply(&b"{}"[..], BOARD),
        Err(TransportError::InvalidReply(_))
    ));
    let oversized = BufReader::new(io::repeat(b' ').take(32 * 1024 * 1024 + 1));
    assert!(matches!(
        decode_reply(oversized, BOARD),
        Err(TransportError::ReplyTooLarge)
    ));

    struct Stalled;
    impl Read for Stalled {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::WouldBlock.into())
        }
    }
    let error = decode_reply(BufReader::new(Stalled), BOARD).unwrap_err();
    assert!(error.to_string().contains("timed out"));
}

#[test]
fn reads_a_captured_ndjson_reply() {
    let path = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/board-reply.ndjson"
    ));
    let snapshot = read_reply(path, BOARD).unwrap();
    assert_eq!(snapshot.revision, 21);
    assert_eq!(snapshot.objects[0].preview(), Some("offline preview"));
}

#[test]
fn camera_keeps_its_anchor_and_culls_using_screen_pixels() {
    let mut camera = Camera::default();
    assert_eq!(camera.zoom(), 1.0);
    assert_eq!(camera.world([20.0, 40.0]), [20.0, 40.0]);
    camera.pan([20.0, -10.0]);
    let anchor = [70.0, 90.0];
    assert_eq!(camera.world(anchor), [50.0, 100.0]);
    camera.zoom_to(0.25, anchor);
    assert_eq!(camera.world(anchor), [50.0, 100.0]);

    let card = camera.screen_frame(Frame {
        x: 30.0,
        y: 40.0,
        w: 40.0,
        h: 80.0,
    });
    assert_eq!(
        card,
        Frame {
            x: 65.0,
            y: 75.0,
            w: 10.0,
            h: 20.0
        }
    );
    assert!(card.contains(anchor));
    assert!(!card.contains([75.0, 80.0]));
    let mut viewport = Frame {
        x: 0.0,
        y: 0.0,
        w: 70.0,
        h: 80.0,
    };
    assert!(card.intersects(viewport));
    viewport.w = 65.0;
    assert!(!card.intersects(viewport));
    viewport.w = 100.0;
    viewport.h = 0.0;
    assert!(!card.intersects(viewport));

    camera.zoom_to(0.1, anchor);
    assert_eq!(camera.zoom(), 0.1);
    assert_eq!(camera.world(anchor), [50.0, 100.0]);
    camera.zoom_to(10.0, anchor);
    assert_eq!(camera.zoom(), 1.0);
    assert_eq!(camera.world(anchor), [50.0, 100.0]);
    camera.zoom_to(f64::NAN, anchor);
    assert_eq!(camera.zoom(), 1.0);
}

#[test]
fn fit_shows_distant_corners_below_the_smallest_preset() {
    let bounds = Frame {
        x: -15_000.,
        y: -9_000.,
        w: 30_000.,
        h: 18_000.,
    };
    let viewport = Frame {
        x: 0.,
        y: 0.,
        w: 960.,
        h: 616.,
    };
    let mut camera = Camera::default();
    camera.pan([500., -1200.]);
    camera.fit(bounds, viewport);

    assert_eq!(camera.zoom(), 912. / 30_000.);
    let fitted = camera.screen_frame(bounds);
    assert!((fitted.x - 24.).abs() < 1e-9);
    assert!((fitted.x + fitted.w - 936.).abs() < 1e-9);
    assert!(fitted.y >= 24. && fitted.y + fitted.h <= 592.);
    let anchor = [48., 64.];
    let held = camera.world(anchor);
    camera.zoom_to(camera.zoom() * 2., anchor);
    assert_eq!(camera.zoom(), 2. * 912. / 30_000.);
    for (before, after) in held.into_iter().zip(camera.world(anchor)) {
        assert!((before - after).abs() < 1e-9);
    }
    for invalid in [0., -1., f64::INFINITY] {
        camera.zoom_to(invalid, anchor);
        assert_eq!(camera.zoom(), 2. * 912. / 30_000.);
    }

    camera.fit(
        bounds,
        Frame {
            w: 40.,
            h: 32.,
            ..viewport
        },
    );
    let tiny = camera.screen_frame(bounds);
    assert!(tiny.w >= 19. && tiny.w <= 40. && tiny.h > 0. && tiny.h <= 32.);
    assert!((tiny.x + tiny.w / 2. - 20.).abs() < 1e-9);
    assert!((tiny.y + tiny.h / 2. - 16.).abs() < 1e-9);
}
