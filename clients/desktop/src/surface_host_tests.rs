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
    use crate::viewer::browser_host::BrowserHost;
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
        fn attached(socket: &std::path::Path, listener: UnixListener) -> (Self, Receiver<(Call, Reply)>, impl Sized) {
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
    fn every_viewer_hears_at_once_that_a_page_did_not_load_and_that_it_is_back() {
        let dir = tempfile::tempdir().unwrap();
        let (socket, listener) = socket(&dir);
        let (host, _tab, live, _queued) = pages::open_on(Link::Socket(socket.clone()));
        let (mut wire, asked, _link) = Wire::attached(&socket, listener);
        let first = wire.open(&host, &asked);
        pages::go_to(&live, "https://example.com/approve");
        pages::draws(&live, "YQ==");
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

    #[test]
    fn a_stream_that_loses_what_its_page_said_ends_and_takes_no_input() {
        let dir = tempfile::tempdir().unwrap();
        let (socket, listener) = socket(&dir);
        let (host, tab, live, queued) = pages::open_on(Link::Socket(socket.clone()));
        let (mut wire, asked, _link) = Wire::attached(&socket, listener);
        let id = wire.open(&host, &asked);
        let stream = lock(&host.0.streams.0).get(&id).unwrap().clone();

        wire.write(json!({"id": "2", "method": "surface.input", "params": {"stream": id, "events": [{"kind": "text", "seq": 1, "text": "a"}]}}));
        let (input, reply) = smol::block_on(asked.recv()).unwrap();
        pages::go_to(&live, "https://example.com/");
        pages::calls(&queued);
        let message = "x".repeat(EARLY_BYTES);
        pages::hear(&live, "Page.javascriptDialogOpening", json!({"type": "confirm", "url": "https://example.com/", "message": message}));
        // It ends at the same moment.
        stream.input(&input, reply);
        assert_eq!(wire.read()["error"]["code"], "not_found", "input was accepted that nobody takes");

        let soon = Instant::now() + Duration::from_secs(10);
        let answered = || pages::calls(&queued).iter().any(|(method, _)| method == "Page.handleJavaScriptDialog");
        while !answered() {
            assert!(Instant::now() < soon, "the page waits for a dialog that nobody was shown");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(lock(&host.0.streams.0).is_empty() && tab.live().is_some(), "only the stream ends");
    }
}

#[test]
fn each_frame_waits_for_the_one_before_to_be_shown() {
    let mut flow = Flow::default();
    assert_eq!(flow.shown(0), Ok(true), "the viewer is there with its first call");
    (flow.sent, flow.waits) = (1, true);
    assert_eq!(flow.shown(0), Ok(false));
    assert!(flow.waits, "an old acknowledgement let a frame go");
    assert_eq!(message(flow.shown(2)), "frame 2 wasn't sent");
    assert_eq!(flow.shown(1), Ok(false));
    assert!(!flow.waits);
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
