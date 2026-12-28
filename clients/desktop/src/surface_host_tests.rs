use super::*;
use crate::viewer::browser_host::tests as pages;

fn message<T>(result: Result<T, Failure>) -> String {
    let failure = result.err().expect("it was taken");
    assert_eq!(failure.code, "invalid_params");
    failure.message
}

#[test]
fn a_batch_is_taken_whole_or_not_at_all() {
    let click = json!({"kind": "mouse", "seq": 1, "action": "down", "x": 1, "y": 2.5});
    let good = [
        click.clone(),
        json!({"kind": "scroll", "seq": 3, "x": 0, "y": 0, "dx": 0, "dy": -3, "gesture": 1}),
        json!({"kind": "key", "seq": 4, "action": "down", "code": 0, "chars": "a", "plain": "a"}),
        json!({"kind": "text", "seq": 5, "text": "é"}),
        json!({"kind": "compose", "seq": 6, "text": "に", "start": 1, "length": 0}),
        json!({"kind": "unmark", "seq": 7}),
        json!({"kind": "focus", "seq": 8, "on": true}),
        json!({"kind": "command", "seq": 9, "name": "paste", "text": ""}),
        json!({"kind": "navigate", "seq": 10, "url": "localhost:3000"}),
    ];
    assert!(checked(&good).is_ok());
    for (bad, why) in [
        (json!({"kind": "mouse", "seq": 1, "action": "up", "x": 1, "y": 1}), "events[1].seq 1 must be above the previous event's 1"),
        (json!({"kind": "mouse", "seq": 2, "action": "press", "x": 1, "y": 1}), "events[1].action must be down, up, drag or move"),
        (json!({"kind": "mouse", "seq": 2, "action": "down", "x": 1, "y": 1, "button": "right"}), "events[1].button must be left"),
        (json!({"kind": "mouse", "seq": 2, "action": "down", "x": 1}), "events[1].y must be a number"),
        (json!({"kind": "text", "seq": 2}), "events[1].text must be a string"),
        (json!({"kind": "command", "seq": 2, "name": "print"}), "events[1].name: unknown command print"),
        (json!({"kind": "command", "seq": 2, "name": "paste"}), "events[1].paste needs its text"),
        (json!({"kind": "navigate", "seq": 2, "url": "javascript:x"}), "events[1].url javascript:x is not an address"),
        (json!({"kind": "tap", "seq": 2}), "events[1].kind: unknown kind tap"),
        (json!({"kind": "unmark"}), "events[1].seq must be a whole number above 0"),
    ] {
        assert_eq!(message(checked(&[click.clone(), bad])), why);
    }
    assert_eq!(message(checked(&[])), "events must hold 1 to 128 events");
    let many: Vec<_> = (1..=129).map(|seq| json!({"kind": "unmark", "seq": seq})).collect();
    assert!(checked(&many[..128]).is_ok() && checked(&many).is_err());
}

#[test]
fn input_that_was_taken_once_is_not_done_again() {
    let flow = Flow { accepted: 4, ..Flow::default() };
    let fresh = flow.fresh((3..=6).map(|seq| json!({"kind": "unmark", "seq": seq})).collect());
    assert_eq!(fresh.iter().map(seq).collect::<Vec<_>>(), [5, 6]);
}

/// Another machine's user typed it for the page that they saw.
#[test]
fn input_that_waits_does_not_reach_another_page() {
    let (_host, _, live, _calls) = pages::open();
    let (_other, _, next, _) = pages::open();
    pages::go_to(&live, "https://example.com/");
    let batch = Batch {
        events: vec![
            json!({"kind": "text", "text": "a"}), json!({"kind": "text", "text": "secret"}), json!({"kind": "key", "action": "up"}),
            json!({"kind": "navigate", "url": "https://example.com/b"}),
        ],
        last: 4,
        seen: Some((Arc::downgrade(&live), live.document())),
        copy: None,
    };
    let mut meant = batch.meant(&live);
    assert_eq!(meant.next().unwrap()["text"], "a");
    pages::go_to(&live, "https://other.example/");
    assert_eq!(meant.next().unwrap()["action"], "up", "a key stays down, or the new page was typed into");
    assert_eq!(meant.next().unwrap()["kind"], "navigate", "an address is for whatever page is there");
    assert!(meant.next().is_none());
    assert_eq!(batch.meant(&next).count(), 0, "it was done with the sign-ins of another profile");
}

/// A viewer that asked for the page, and has not said that it is ready for it.
#[cfg(unix)]
mod early {
    use super::*;
    use crate::viewer::{board_tabs::BoardKey, browser_host::BrowserHost, web_engine};
    use easl_desktop::{Link, client_link::{ClientLink, Identity, Service}};
    use std::{io::{BufRead, BufReader, Write}, os::unix::{fs::PermissionsExt, net::{UnixListener, UnixStream}}};

    /// Leaves each call to the test.
    struct Calls(Sender<(Call, Reply)>);

    impl Service for Calls {
        fn serves(&self) -> Vec<&'static str> {
            Streams::SERVES.to_vec()
        }

        fn call(&self, call: Call, reply: Reply) {
            let _ = self.0.try_send((call, reply));
        }
    }

    struct Wire(BufReader<UnixStream>);

    /// What keeps the app's side of a link going.
    type Kept = (ClientLink, smol::Task<()>);

    impl Wire {
        fn read(&mut self) -> Value {
            let mut line = String::new();
            self.0.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        }

        fn write(&mut self, line: Value) {
            self.0.get_mut().write_all(format!("{line}\n").as_bytes()).unwrap();
        }

        /// The app's side of a link of the board "brd_a" at `socket`, once it is there.
        fn attached(socket: &std::path::Path, listener: UnixListener) -> (Self, Receiver<(Call, Reply)>, Kept) {
            let (send, asked) = channel::unbounded();
            let (client, worker) =
                ClientLink::new(Link::Socket(socket.into()), "brd_a", Arc::new(Identity::claim(None)), vec![Arc::new(Calls(send))]);
            let worker = smol::spawn(worker);
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            let mut wire = Self(BufReader::new(stream));
            let attach = wire.read();
            wire.write(json!({"id": attach["id"], "ok": true, "result": {}}));
            (wire, asked, (client, worker))
        }

        fn open(&mut self, host: &BrowserHost, asked: &Receiver<(Call, Reply)>) -> String {
            let events = ["surface.frame", "surface.dialog", "surface.notice"];
            self.write(json!({"id": "1", "method": "surface.stream", "params": {"id": "obj_a"}, "surfaceEvents": events}));
            let (call, reply) = smol::block_on(asked.recv()).unwrap();
            host.0.streams.call(&host.0, call, reply);
            loop {
                let line = self.read();
                if line["id"] == "1" {
                    return line["result"]["stream"].as_str().unwrap().to_owned();
                }
            }
        }

        /// Tells the app that the viewer of `stream` shows its frame `seq`.
        fn shows(&mut self, host: &BrowserHost, asked: &Receiver<(Call, Reply)>, stream: &str, seq: u64) {
            self.write(json!({"id": "2", "method": "surface.ack", "params": {"stream": stream, "frame": seq}}));
            let (call, reply) = smol::block_on(asked.recv()).unwrap();
            host.0.streams.call(&host.0, call, reply);
        }

        fn frame(&mut self) -> Value {
            loop {
                let mut line = self.read();
                if line["event"] == "surface.frame" {
                    return line["data"].take();
                }
            }
        }
    }

    fn socket(dir: &tempfile::TempDir) -> (std::path::PathBuf, UnixListener) {
        let socket = dir.path().join("easl.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
        (socket, listener)
    }

    #[test]
    fn a_tile_is_read_from_the_board_that_asks_and_another_boards_does_not_close_its_page() {
        // A board restored from another's file has its tiles at the same ids.
        let other = json!({"object": {
            "id": "obj_a", "type": "browser", "frame": {"x": 0, "y": 0, "w": 720, "h": 460}, "z": 0, "rev": 1,
            "props": {"url": "https://example.com/", "profile": "work"},
        }});
        for older in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (socket, listener) = socket(&dir);
            let link = Link::Socket(socket.clone());
            let (host, tab, _live, _queued) = pages::open_on(link.clone());
            // Its tab is behind, so the app reads the tile each time.
            host.leave(&BoardKey::new(link, "brd_a".into()));
            let (mut wire, asked, _link) = Wire::attached(&socket, listener);
            wire.write(json!({"id": "1", "method": "surface.stream", "params": {}}));
            let (call, _reply) = smol::block_on(asked.recv()).unwrap();
            let app = host.clone();
            let read = smol::spawn(async move { app.0.asked(&call.link, "obj_a").await.is_ok() });
            let asked = wire.read();
            assert_eq!((&asked["method"], &asked["params"]), (&json!("object.get"), &json!({"id": "obj_a", "board": "brd_a"})));
            if older {
                wire.write(json!({"id": asked["id"], "ok": false, "error": {"code": "invalid_params", "message": "unknown param board"}}));
                let asked = wire.read();
                assert_eq!(asked["params"], json!({"id": "obj_a"}));
                wire.write(json!({"id": asked["id"], "ok": true, "result": other}));
            } else {
                wire.write(json!({"id": asked["id"], "ok": true, "result": other}));
            }
            assert!(smol::block_on(read));
            // The tile of the board that was named has another profile by now. Of the other one nobody knows whose it is.
            assert_eq!(tab.live().is_some(), older);
        }
    }

    #[test]
    fn every_viewer_hears_at_once_that_a_page_did_not_load_and_that_it_is_back() {
        let dir = tempfile::tempdir().unwrap();
        let (socket, listener) = socket(&dir);
        let (host, _tab, live, _queued) = pages::open_on(Link::Socket(socket.clone()));
        let (mut wire, asked, _link) = Wire::attached(&socket, listener);
        let first = wire.open(&host, &asked);
        pages::go_to(&live, "https://example.com/approve");
        pages::draws(&live, 1, "YQ==");
        wire.shows(&host, &asked, &first, 0);
        let approve = wire.frame();
        assert!(approve.get("failed").is_none(), "{approve}");
        wire.shows(&host, &asked, &first, 1);

        // The browser has drawn nothing since.
        pages::fails(&live, "http://ada:secret@localhost:54545/callback?code=secret#secret");
        let failed = json!({"url": "http://localhost:54545/callback", "reason": ""});
        let told = wire.frame();
        assert_eq!((&told["seq"], &told["data"], &told["failed"]), (&json!(2), &json!("YQ=="), &failed));
        assert!(!told.to_string().contains("secret"), "{told}");

        let later = wire.open(&host, &asked);
        wire.shows(&host, &asked, &later, 0);
        let told = wire.frame();
        assert_eq!((&told["stream"], &told["seq"], &told["failed"]), (&json!(later), &json!(1), &failed));

        wire.shows(&host, &asked, &first, 2);
        wire.shows(&host, &asked, &later, 1);
        pages::go_to(&live, "http://localhost:54545/callback");
        for _ in 0..2 {
            let back = wire.frame();
            assert!(back.get("failed").is_none(), "{back}");
        }
    }

    struct Viewer {
        host: BrowserHost,
        tab: Arc<Tab>,
        live: Arc<Live>,
        /// What the browser was asked.
        queued: Receiver<web_engine::Queued>,
        wire: Wire,
        asked: Receiver<(Call, Reply)>,
        id: String,
        stream: Arc<Stream>,
        _held: (tempfile::TempDir, (ClientLink, smol::Task<()>)),
    }

    impl Viewer {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (socket, listener) = socket(&dir);
            let (host, tab, live, queued) = pages::open_on(Link::Socket(socket.clone()));
            let (mut wire, asked, held) = Wire::attached(&socket, listener);
            let id = wire.open(&host, &asked);
            let stream = lock(&host.0.streams.0).get(&id).unwrap().clone();
            Self { host, tab, live, queued, wire, asked, id, stream, _held: (dir, held) }
        }

        fn call(&mut self, method: &str, mut params: Value) -> (Call, Reply) {
            params["stream"] = self.id.clone().into();
            self.wire.write(json!({"id": "2", "method": method, "params": params}));
            smol::block_on(self.asked.recv()).unwrap()
        }

        /// What the viewer hears of `events`.
        fn input(&mut self, events: Value) -> Value {
            let (call, reply) = self.call("surface.input", json!({"events": events}));
            self.stream.input(&call, reply);
            self.wire.read()
        }

        /// The viewer has shown `frame`, or is ready for one with 0.
        fn shows(&mut self, frame: u64) {
            let (call, reply) = self.call("surface.ack", json!({"frame": frame}));
            self.host.0.streams.call(&self.host.0, call, reply);
        }

        /// The data of the next frame that the viewer gets.
        fn frame(&mut self) -> Value {
            self.whole_frame()["data"].take()
        }

        fn whole_frame(&mut self) -> Value {
            loop {
                let mut line = self.wire.read();
                if line["event"] == "surface.frame" {
                    return line["data"].take();
                }
            }
        }

        fn sent(&self) -> u64 {
            lock(&self.stream.flow).sent
        }

        /// The next input that the browser gets.
        fn taken(&self) -> Value {
            let soon = Instant::now() + Duration::from_secs(10);
            loop {
                match self.queued.try_recv().map(|call| web_engine::sent(&call)) {
                    Ok(call) if call["method"].as_str().unwrap().starts_with("Input.") => return call,
                    Ok(_) => {}
                    Err(_) => {
                        assert!(Instant::now() < soon, "the page got no more input");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            }
        }
    }

    fn mouse(action: &str, seq: u64) -> Value {
        json!({"kind": "mouse", "action": action, "seq": seq, "x": seq, "y": 1, "clicks": 1})
    }

    #[test]
    fn a_stream_that_loses_what_its_page_said_ends_and_takes_no_input() {
        let mut viewer = Viewer::new();
        let (input, reply) = viewer.call("surface.input", json!({"events": [{"kind": "text", "seq": 1, "text": "a"}]}));
        pages::go_to(&viewer.live, "https://example.com/");
        pages::calls(&viewer.queued);
        let message = "x".repeat(EARLY_BYTES);
        pages::hear(&viewer.live, "Page.javascriptDialogOpening", json!({"type": "confirm", "url": "https://example.com/", "message": message}));
        // It ends at the same moment.
        viewer.stream.input(&input, reply);
        assert_eq!(viewer.wire.read()["error"]["code"], "not_found", "input was accepted that nobody takes");

        let soon = Instant::now() + Duration::from_secs(10);
        let answered = || pages::calls(&viewer.queued).iter().any(|(method, _)| method == "Page.handleJavaScriptDialog");
        while !answered() {
            assert!(Instant::now() < soon, "the page waits for a dialog that nobody was shown");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(lock(&viewer.host.0.streams.0).is_empty() && viewer.tab.live().is_some(), "only the stream ends");
    }

    /// A hand moves faster than a busy page draws.
    #[test]
    fn a_click_on_a_page_that_is_behind_waits_for_no_moves_and_ends_no_stream() {
        let mut viewer = Viewer::new();
        for seq in 1..=300 {
            assert_eq!(viewer.input(json!([mouse("move", seq)]))["result"], json!({"accepted": 1}));
        }
        assert_eq!(viewer.input(json!([mouse("move", 301), mouse("down", 302)]))["result"], json!({"accepted": 2}));
        // The page has answered none of it.
        let mut moves = 0;
        let pressed = loop {
            let call = viewer.taken();
            if call["params"]["type"] == "mousePressed" {
                break call;
            }
            moves += 1;
            assert_eq!(call["params"]["type"], "mouseMoved");
            assert!(call["params"]["x"] == 301. || moves < 3, "the page was handed every move that it was too slow for: {call}");
        };
        assert_eq!(pressed["params"]["x"], 302.);
        // The first moves may have waited so long that they count as delivered.
        assert!(lock(&viewer.stream.flow).delivered < 302, "the page has no click yet");

        // A key goes another way in the browser, so it could come before the click.
        viewer.input(json!([{"kind": "text", "seq": 303, "text": "a"}]));
        viewer.input(json!([mouse("up", 304)]));
        std::thread::sleep(Duration::from_millis(50));
        assert!(viewer.queued.is_empty(), "the page was typed into before it had the click");
        viewer.live.page.reply(&pressed, json!({}));
        let typed = viewer.taken();
        assert_eq!(typed["method"], "Input.insertText");
        viewer.live.page.reply(&typed, json!({}));
        assert_eq!(viewer.taken()["params"]["type"], "mouseReleased");
    }

    #[test]
    fn a_click_on_a_new_page_does_not_go_with_the_moves_over_the_one_before() {
        let mut viewer = Viewer::new();
        viewer.input(json!([mouse("move", 1)]));
        let slow = viewer.taken();
        viewer.input(json!([mouse("move", 2)]));
        pages::go_to(&viewer.live, "https://other.example/");
        viewer.input(json!([mouse("down", 3), mouse("up", 4)]));
        viewer.live.page.reply(&slow, json!({}));
        let pressed = viewer.taken();
        assert_eq!((&pressed["params"]["type"], &pressed["params"]["x"]), (&json!("mousePressed"), &json!(3.)));
        assert_eq!(viewer.taken()["params"]["type"], "mouseReleased");
    }

    /// The browser keeps the order of what a mouse does, but not of that and a key.
    #[test]
    fn a_key_with_a_move_before_it_waits_for_the_moves_that_the_page_has_not_taken() {
        let mut viewer = Viewer::new();
        viewer.input(json!([mouse("move", 1)]));
        let slow = viewer.taken();
        viewer.input(json!([mouse("move", 2), {"kind": "text", "seq": 3, "text": "a"}]));
        std::thread::sleep(Duration::from_millis(50));
        assert!(viewer.queued.is_empty(), "the page was typed into before it had the move");
        viewer.live.page.reply(&slow, json!({}));
        assert_eq!(viewer.taken()["params"]["x"], 2.);
        assert_eq!(viewer.taken()["method"], "Input.insertText");
    }

    #[test]
    fn a_stroke_and_a_scroll_on_a_page_that_is_behind_lose_nothing() {
        for (first, rest) in [(mouse("down", 1), "drag"), (json!({"kind": "text", "seq": 1, "text": "a"}), "scroll")] {
            let mut viewer = Viewer::new();
            viewer.input(json!([first]));
            let taken = viewer.taken();
            for seq in 2..=1000 {
                let event = match rest {
                    "drag" => mouse("drag", seq),
                    _ => json!({"kind": "scroll", "seq": seq, "x": seq, "y": 1, "dx": 0, "dy": -1, "precise": true}),
                };
                assert_eq!(viewer.input(json!([event]))["result"], json!({"accepted": 1}));
            }
            viewer.live.page.reply(&taken, json!({}));
            for seq in 2..=1000 {
                let call = viewer.taken();
                assert_eq!(call["params"]["x"], f64::from(seq), "after {rest}");
                viewer.live.page.reply(&call, json!({}));
            }
        }
    }

    #[test]
    fn what_a_click_does_shows_before_the_frame_from_before_it_is_acknowledged() {
        for pair in [true, false] {
            let mut viewer = Viewer::new();
            viewer.shows(0);
            if pair {
                viewer.shows(0);
            }
            pages::draws(&viewer.live, 1, "one");
            assert_eq!(viewer.frame(), "one");
            pages::draws(&viewer.live, 2, "two");
            viewer.input(json!([mouse("down", 1), mouse("up", 2)]));
            viewer.taken();
            let up = viewer.taken();
            assert_eq!(viewer.sent(), 1, "a frame went out though nobody did anything");
            viewer.live.page.reply(&up, json!({}));
            let soon = Instant::now() + Duration::from_secs(10);
            while lock(&viewer.stream.flow).delivered != 2 {
                assert!(Instant::now() < soon);
                std::thread::sleep(Duration::from_millis(1));
            }
            // As when the page says that it loads.
            viewer.stream.offer(&viewer.live);
            assert_eq!(viewer.sent(), 1, "what was drawn before the click went out for it");
            pages::draws(&viewer.live, 3, "clicked");
            if pair {
                assert_eq!(viewer.frame(), "clicked");
                pages::draws(&viewer.live, 4, "four");
                assert_eq!(viewer.sent(), 2, "a click let every frame go");
            } else {
                assert_eq!(viewer.sent(), 1, "a viewer that takes one frame at a time got two");
                viewer.shows(1);
                assert_eq!(viewer.frame(), "clicked");
            }
        }
    }

    /// A viewer ends a stream whose frames skip one.
    #[test]
    fn a_frame_does_not_go_out_before_a_large_one_from_another_thread() {
        let mut viewer = Viewer::new();
        viewer.shows(0);
        viewer.shows(0);
        let live = viewer.live.clone();
        // It takes a while to write.
        let large = std::thread::spawn(move || pages::draws(&live, 1, &"a".repeat(32 << 20)));
        while viewer.sent() == 0 {
            std::hint::spin_loop();
        }
        lock(&viewer.stream.flow).spare = Some(1);
        pages::draws(&viewer.live, 2, "small");
        large.join().unwrap();
        assert_eq!([viewer.whole_frame(), viewer.whole_frame()].map(|frame| frame["seq"].clone()), [json!(1), json!(2)]);
    }

    /// Chrome's first frame of a page that was sized anew may be of the size before, scaled to fit. A viewer
    /// ends a stream whose picture is not as large as it is said to be, and its tile then stays without a page.
    #[test]
    fn a_picture_is_said_to_be_as_large_as_it_is() {
        for format in [image::ImageFormat::Jpeg, image::ImageFormat::Png] {
            let mut viewer = Viewer::new();
            viewer.shows(0);
            let mut file = std::io::Cursor::new(Vec::new());
            // More than the part that is read for the size.
            image::RgbImage::from_fn(301, 203, |x, y| image::Rgb([(x * 7) as u8, (y * 11) as u8, (x * y) as u8])).write_to(&mut file, format).unwrap();
            pages::draws(&viewer.live, 1, &STANDARD.encode(file.into_inner()));
            let frame = viewer.whole_frame();
            assert_eq!((&frame["width"], &frame["height"]), (&json!(301), &json!(203)), "{format:?}");
        }
    }

    /// Chrome stops at the third frame that nobody takes, while a slow connection carries the first.
    #[test]
    fn a_viewer_on_a_slow_connection_gets_what_the_page_looks_like_now() {
        for draws_on in [true, false] {
            let mut viewer = Viewer::new();
            viewer.shows(0);
            for (id, data) in (1..).zip(["shown", "old", "older", "stopped"]) {
                pages::draws(&viewer.live, id, data);
            }
            assert_eq!(viewer.frame(), "shown");
            pages::calls(&viewer.queued);
            viewer.shows(1);
            if draws_on {
                assert!(pages::calls(&viewer.queued).iter().any(|(method, _)| method == "Page.screencastFrameAck"), "the browser was not let go on");
                pages::draws(&viewer.live, 5, "now");
            }
            assert_eq!(viewer.frame(), if draws_on { "now" } else { "stopped" });
        }
    }

    #[test]
    fn what_a_page_that_takes_nothing_may_have_waiting_is_bounded() {
        let mut viewer = Viewer::new();
        let typed = |seq: u64| json!([{"kind": "text", "seq": seq, "text": "a"}]);
        viewer.input(typed(1));
        viewer.taken();
        for seq in 2..QUEUE as u64 + 2 {
            assert_eq!(viewer.input(typed(seq))["ok"], true);
        }
        assert_eq!(viewer.input(typed(QUEUE as u64 + 2))["error"]["code"], "unavailable");
        assert_eq!(lock(&viewer.stream.flow).accepted, QUEUE as u64 + 1, "refused input was taken");
    }
}

#[test]
fn each_frame_waits_for_the_one_before_to_be_shown() {
    let mut flow = Flow::default();
    assert_eq!(flow.shown(0), Ok(true), "the viewer is there with its first call");
    flow.sent = 2;
    assert_eq!(flow.shown(1), Ok(false));
    assert_eq!(flow.shown(0), Ok(false));
    assert_eq!(flow.shown, 1, "an old acknowledgement let a frame go");
    assert_eq!(message(flow.shown(3)), "frame 3 wasn't sent");
}

#[test]
fn a_dialog_takes_only_an_answer_of_its_kind() {
    let said = |value: Value| -> Said { serde_json::from_value(value).unwrap() };
    let wrong = |value: Value, fits| message(given(said(value), fits));
    assert_eq!(wrong(json!({"accept": true, "text": "x"}), Fits::Yes), "text answers a prompt only");
    assert_eq!(wrong(json!({"accept": true, "password": "x"}), Fits::Text), "user and password answer a login only");
    assert_eq!(wrong(json!({"accept": true, "choice": 1}), Fits::Login), "choice answers a select only");
    assert_eq!(wrong(json!({"accept": true, "choice": 3}), Fits::Choice(3)), "accepting this select takes a choice below 3");
    assert_eq!(wrong(json!({"accept": true}), Fits::Choice(3)), "accepting this select takes a choice below 3");
    let file = |bytes: usize| json!({"name": "a.txt", "type": "text/plain", "data": STANDARD.encode(vec![0; bytes])});
    let one = Fits::Files { multiple: false };
    let many = Fits::Files { multiple: true };
    assert_eq!(wrong(json!({"accept": true, "files": []}), one), "accepting this file picker takes one file");
    assert_eq!(wrong(json!({"accept": true, "files": [file(1), file(1)]}), one), "accepting this file picker takes one file");
    assert_eq!(wrong(json!({"accept": false, "files": [file(1)]}), one), "a cancelled file picker takes no files");
    assert_eq!(wrong(json!({"accept": true, "files": [file(5 << 20), file(5 << 20)]}), many), "the files are over 8 MiB");
    assert_eq!(wrong(json!({"accept": true, "files": [{"name": "../a", "type": "", "data": ""}]}), one), "a file has a name, a type and base64 data");

    assert!(matches!(given(said(json!({"accept": true, "files": [file(3), file(4)]})), many), Ok(Given::Files(files)) if files.as_array().unwrap().len() == 2));
    assert!(matches!(given(said(json!({"accept": false})), one), Ok(Given::Answer(AnswerValue::Cancel))));
    assert!(matches!(given(said(json!({"accept": true, "text": ""})), Fits::Text), Ok(Given::Answer(AnswerValue::Text(text))) if text.is_empty()));
    let login = given(said(json!({"accept": true, "user": "ada", "password": "pw"})), Fits::Login);
    assert!(matches!(login, Ok(Given::Answer(AnswerValue::Login { user, password })) if user == "ada" && password.as_str() == "pw"));
}
