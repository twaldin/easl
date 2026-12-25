use easl_desktop::{
    Ask, AskContext, AskOption, BoardSnapshot, Camera, Frame, Kind, Scene, TransportError,
    decode_reply, read_reply,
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
fn reads_terminal_home_as_board_metadata_in_captures() {
    let mut response = reply(vec![object(
        "obj_shell",
        "terminal",
        1.0,
        json!({"terminalHome": "/tile/does-not-own-the-namespace"}),
    )]);
    assert_eq!(
        Scene::from_snapshot(decode(response.clone()).unwrap()).terminal_home,
        None
    );
    response["result"]["terminalHome"] = json!("/board's home");
    assert_eq!(
        Scene::from_snapshot(decode(response.clone()).unwrap()).terminal_home.as_deref(),
        Some("/board's home")
    );
    response["result"]["terminalHome"] = json!({"malformed": true});
    assert!(Scene::from_snapshot(decode(response).unwrap()).object("obj_shell").is_some());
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
    // A level arrow, between free points, has no height on the wire.
    let mut arrow = object(
        "obj_arrow",
        "arrow",
        10.0,
        json!({"from": {"point": [-20, 0]}, "to": {"point": [80, 0]}}),
    );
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

fn ask(id: &str, y: f64, props: Value) -> Value {
    let mut ask = object(id, "question", 1.0, props);
    ask["frame"]["y"] = json!(y);
    ask
}

fn at(y: f64) -> Option<Frame> {
    Some(Frame {
        x: -20.0,
        y,
        w: 100.0,
        h: 80.0,
    })
}

fn open(
    id: &str,
    question: &str,
    asker: Option<&str>,
    model: Option<&str>,
    frame: Option<Frame>,
) -> Ask {
    Ask {
        board: BOARD.into(),
        id: id.into(),
        rev: 9,
        question: question.into(),
        asker: asker.map(Into::into),
        model: model.map(Into::into),
        frame,
        options: vec![],
        context: vec![],
        ask_confidence: false,
        expires_at: None,
    }
}

#[test]
fn projects_open_asks_before_the_scene_drops_what_it_cannot_draw() {
    let same = "Ship it?";
    let builder = object(
        "obj_builder",
        "terminal",
        1.0,
        json!({"title": "Builder", "agent": {"kind": "omp", "model": "anthropic/explicit"}}),
    );
    let bystander = object(
        "obj_bystander",
        "terminal",
        2.0,
        json!({"title": "Bystander", "agent": {"kind": "omp", "model": "openai/bystander"}}),
    );
    let note = object(
        "obj_note",
        "note",
        3.0,
        json!({"title": "Builder notes", "agent": {"model": "not/an/agent"}}),
    );
    let mut off_canvas = ask(
        "obj_off_canvas",
        10.0,
        json!({"question": same, "status": "open", "asker": {"name": "cos", "host": "mini"}}),
    );
    off_canvas["frame"]["w"] = json!(0);
    let drawn = ask(
        "obj_drawn",
        20.0,
        json!({"question": same, "status": "open", "asker": {"tile": "obj_builder"}, "expiresAt": "2999-01-01T00:00:00Z"}),
    );
    let not_an_agent = ask(
        "obj_note_ask",
        30.0,
        json!({"question": "Who asks?", "asker": {"tile": "obj_note"}}),
    );
    let legacy = ask("obj_legacy", 40.0, json!({"question": "Legacy?"}));
    let answered = ask(
        "obj_answered",
        0.0,
        json!({"question": same, "status": "answered", "answer": {"option": "a"}, "asker": {"tile": "obj_builder"}}),
    );
    let cancelled = ask(
        "obj_cancelled",
        0.0,
        json!({"question": same, "status": "cancelled", "archived": true}),
    );
    let expired = ask(
        "obj_expired",
        0.0,
        json!({"question": same, "status": "expired", "expiresAt": "2000-01-01T00:00:00Z"}),
    );
    let snapshot = decode(reply(vec![
        legacy,
        answered,
        not_an_agent,
        builder,
        cancelled,
        drawn,
        bystander,
        expired,
        note,
        off_canvas,
    ]))
    .unwrap();
    let scene = Scene::from_snapshot(snapshot);

    assert_eq!(
        scene.asks,
        [
            open("obj_off_canvas", same, Some("cos@mini"), None, None),
            Ask {
                ask_confidence: false,
                expires_at: Some("2999-01-01T00:00:00Z".into()),
                ..open(
                    "obj_drawn",
                    same,
                    Some("Builder"),
                    Some("anthropic/explicit"),
                    at(20.0),
                )
            },
            open("obj_note_ask", "Who asks?", None, None, at(30.0)),
            open("obj_legacy", "Legacy?", None, None, at(40.0)),
        ]
    );
    let drawn: Vec<_> = scene.objects.iter().map(|item| item.id.as_str()).collect();
    assert!(!drawn.contains(&"obj_off_canvas"));
    assert!(drawn.contains(&"obj_answered") && !drawn.contains(&"obj_cancelled"));
}

#[test]
fn projects_ask_options_recommendation_context_and_expiry_from_board_get() {
    // A question as easld's board.get returns it after `object.create`.
    let asked = json!({
        "createdAt": 818444297.2266951, "createdBy": {"kind": "user"},
        "frame": {"h": 344, "w": 460, "x": 0, "y": 0}, "id": "obj_asked",
        "props": {
            "asker": {"host": "mini", "name": "cos"}, "expiresAt": "2999-01-01T00:00:00Z",
            "context": [
                {"object": "obj_builder"},
                7,
                {"url": "https://example.com", "object": "obj_builder"},
                {"object": "not an id"},
                {"url": "https://example.com", "lines": null},
                {"path": "notes/skip", "lines": {"start": 2, "end": 1}},
                {"path": "notes/skip", "lines": {"start": 1.5, "end": 3}},
                {"path": "notes/skip", "extra": true},
                {"url": "https://example.com/one"},
                {"path": "notes/one"},
                {"path": "notes/two", "lines": {"start": 8, "end": 12}},
                {"path": "notes/three", "lines": {"start": 2, "end": 2}},
            ],
            "options": [
                {"id": "now", "label": "Ship now", "why": "the fix is small"},
                {"id": "later", "label": "After #28"},
            ],
            "question": "Ship the drawer?", "recommended": "now", "status": "open",
        },
        "rev": 1, "type": "question", "updatedAt": 818444297.2266951, "z": 1,
    });
    let mut plain = asked.clone();
    plain["id"] = json!("obj_plain");
    plain["frame"]["y"] = json!(400);
    let props = plain["props"].as_object_mut().unwrap();
    props.remove("recommended");
    props.insert("expiresAt".into(), json!("2999-01-01T00:00:00.125-05:30"));
    props.remove("context");
    // As easld reads options: an entry without a string id and label is skipped, not its siblings.
    let mut mixed = asked.clone();
    mixed["id"] = json!("obj_mixed");
    mixed["frame"]["y"] = json!(800);
    mixed["props"]["options"] = json!([
        {"id": "now"},
        7,
        null,
        {"label": "No id"},
        {"id": 1, "label": "Numeric id"},
        {"id": "x", "label": 5},
        {"id": "later", "label": "After #28", "why": 3},
        {"id": "now", "label": "Ship now", "why": "the fix is small", "extra": true},
    ]);
    mixed["props"]["recommended"] = json!("later");
    mixed["props"]["expiresAt"] = json!("2999-02-30T00:00:00Z");
    let mut malformed = asked.clone();
    malformed["id"] = json!("obj_malformed");
    malformed["frame"]["y"] = json!(1200);
    malformed["props"]["options"] = json!({"id": "now", "label": "Ship now"});
    malformed["props"]["recommended"] = json!(["now"]);
    malformed["props"]["expiresAt"] = json!(1);
    malformed["props"]["context"] = json!({"object": "obj_builder"});
    let scene = Scene::from_snapshot(decode(reply(vec![malformed, mixed, plain, asked])).unwrap());

    let option = |id: &str, label: &str, why: Option<&str>, recommended: bool| AskOption {
        id: id.into(),
        label: label.into(),
        why: why.map(Into::into),
        recommended,
    };
    let [asked, plain, mixed, malformed] = &scene.asks[..] else {
        panic!("expected four open asks: {:?}", scene.asks);
    };
    assert_eq!(asked.asker.as_deref(), Some("cos@mini"));
    assert_eq!(
        asked.options,
        [
            option("now", "Ship now", Some("the fix is small"), true),
            option("later", "After #28", None, false),
        ]
    );
    assert_eq!(asked.expires_at.as_deref(), Some("2999-01-01T00:00:00Z"));
    assert_eq!(
        asked.context,
        [
            AskContext::Object("obj_builder".into()),
            AskContext::Url("https://example.com/one".into()),
            AskContext::Path("notes/one".into(), None),
            AskContext::Path("notes/two".into(), Some((8, 12))),
            AskContext::Path("notes/three".into(), Some((2, 2))),
        ]
    );
    assert!(plain.options.iter().all(|option| !option.recommended));
    assert_eq!(plain.options.len(), 2);
    assert_eq!(
        plain.expires_at.as_deref(),
        Some("2999-01-01T00:00:00.125-05:30")
    );
    assert!(plain.context.is_empty());
    assert_eq!(
        mixed.options,
        [
            option("later", "After #28", None, true),
            option("now", "Ship now", Some("the fix is small"), false),
        ]
    );
    assert_eq!(mixed.expires_at, None);
    assert_eq!((malformed.options.len(), &malformed.expires_at), (0, &None));
    assert!(malformed.context.is_empty());
}

#[test]
fn malformed_home_metadata_is_left_out_without_failing_the_snapshot() {
    let terminal = object(
        "obj_term",
        "terminal",
        1.0,
        json!({"name": "Builder", "agent": {"model": 42}}),
    );
    let untitled = object("obj_untitled", "terminal", 2.0, json!({"agent": "omp"}));
    let note = object(
        "obj_note",
        "note",
        3.0,
        json!({"status": 5, "asker": 3, "agent": []}),
    );
    let a = ask(
        "obj_a",
        10.0,
        json!({"question": "A", "status": 7, "expiresAt": {"at": 1}, "asker": {"tile": "obj_term", "name": ["cos"], "host": "mini"}}),
    );
    let b = ask(
        "obj_b",
        20.0,
        json!({"question": "B", "status": "someday", "asker": "obj_term"}),
    );
    let c = ask(
        "obj_c",
        30.0,
        json!({"question": "C", "asker": {"tile": "obj_untitled", "name": null}}),
    );
    let snapshot = decode(reply(vec![terminal, untitled, note, a, b, c])).unwrap();
    let scene = Scene::from_snapshot(snapshot);

    assert_eq!(scene.objects.len(), 6);
    assert_eq!(
        scene.asks,
        [
            open("obj_a", "A", Some("Builder"), None, at(10.0)),
            open("obj_b", "B", None, None, at(20.0)),
            open("obj_c", "C", None, None, at(30.0)),
        ]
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
