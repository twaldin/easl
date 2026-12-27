use super::*;
use gpui::DevicePixels;
use image::{
    ExtendedColorType, ImageEncoder,
    codecs::{jpeg::JpegEncoder, png::PngEncoder},
};
use smol::net::unix::{UnixListener, UnixStream};
use std::os::unix::fs::PermissionsExt;

const BOARD: &str = "brd_browser";
const TILE: &str = "obj_browser";
const STREAM: &str = "str_browser";
const IDR: &[u8] = include_bytes!("../tests/surface-high444.esv1");

struct Peer(BufReader<UnixStream>);

impl Peer {
    async fn call(&mut self, method: &str) -> Value {
        let mut line = String::new();
        self.0.read_line(&mut line).await.unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["method"], method, "{request}");
        request
    }

    async fn send(&mut self, message: Value) {
        let mut line = serde_json::to_vec(&message).unwrap();
        line.push(b'\n');
        self.0.get_mut().write_all(&line).await.unwrap();
    }

    async fn reply(&mut self, request: Value, result: Value) {
        self.send(json!({"id": request["id"], "ok": true, "result": result}))
            .await;
    }

    async fn opening(&mut self) -> Value {
        let subscribe = self.call("events.subscribe").await;
        assert_eq!(
            subscribe["params"],
            json!({
                "board": BOARD, "events": ["surface.frame", "surface.notice", "surface.dialog", "surface.scrollUnhandled"]
            })
        );
        self.reply(subscribe, json!({})).await;
        let open = self.call("surface.stream").await;
        assert_eq!(
            open["params"],
            json!({"id": TILE, "scale": 1.5, "format": "h264"})
        );
        open
    }

    async fn open(&mut self, output: &Receiver<Output>) -> Value {
        let ack = self.open_with(None).await;
        assert!(matches!(output.recv().await, Ok(Output::ScrollGestures(false))));
        ack
    }

    async fn open_with(&mut self, gestures: Option<bool>) -> Value {
        let open = self.opening().await;
        let mut result = json!({"stream": STREAM, "size": {"w": 80, "h": 40}, "scale": 1.5});
        if let Some(gestures) = gestures {
            result["scrollGestures"] = json!(gestures);
        }
        self.reply(open, result).await;
        let first = self.ack(0).await;
        let second = self.ack(0).await;
        self.reply(second, json!({})).await;
        first
    }

    async fn ack(&mut self, seq: u64) -> Value {
        let ack = self.call("surface.ack").await;
        assert_eq!(ack["params"], json!({"stream": STREAM, "frame": seq}));
        ack
    }

    async fn progress(&mut self, seq: u64, offset: usize) -> Value {
        let progress = self.call("surface.progress").await;
        assert_eq!(
            progress["params"],
            json!({"stream": STREAM, "frame": seq, "offset": offset})
        );
        progress
    }

    async fn stop(&mut self) {
        let stop = self.call("surface.stop").await;
        assert_eq!(stop["params"], json!({"stream": STREAM}));
        self.reply(stop, json!({"stopped": true})).await;
        self.eof().await;
    }

    async fn stopping(&mut self, output: &Receiver<Output>) -> Value {
        let stop = self.call("surface.stop").await;
        assert_eq!(stop["params"], json!({"stream": STREAM}));
        assert!(output.recv().await.is_err(), "output remained open during stop");
        stop
    }

    async fn eof(&mut self) {
        let mut line = String::new();
        self.0.read_line(&mut line).await.unwrap();
        assert!(
            line.is_empty(),
            "unexpected request before disconnect: {line}"
        );
    }

    async fn event(&mut self, name: &str, board: &str, data: Value) {
        self.send(json!({"event": name, "board": board, "data": data})).await;
    }

    async fn dialog(&mut self, id: &str, kind: &str, text: Option<&str>) {
        let mut data = dialog_data(STREAM, id, kind);
        if let Some(text) = text {
            data["text"] = json!(text);
        }
        self.event("surface.dialog", BOARD, data).await;
    }

    async fn answer(&mut self, id: &str, accept: bool, text: Option<&str>) -> Value {
        let answer = self.call("surface.answer").await;
        let mut params = json!({"stream": STREAM, "dialog": id, "accept": accept});
        if let Some(text) = text {
            params["text"] = json!(text);
        }
        assert_eq!(answer["params"], params);
        answer
    }

    async fn frame(&mut self, data: Value) {
        self.send(json!({"event": "surface.frame", "board": BOARD, "data": data}))
            .await;
    }
}

fn exercise<F: Future<Output = ()>>(
    peer: impl FnOnce(Peer, Sender<Input>, Receiver<Output>) -> F,
) -> Result<()> {
    smol::block_on(async {
        let (client, server) = UnixStream::pair().unwrap();
        let (send, input) = bounded(256);
        let (pictures, receive) = bounded(1);
        let sender = send.clone();
        let mut inputs = Inputs::new(&input, &sender);
        future::or(
            async {
                future::zip(
                    async {
                        let mut wire = Wire::new(client);
                        let opened = inputs.until(wire.open(BOARD, TILE, 1.5, Duration::from_secs(1))).await.transpose();
                        let served = match opened {
                            Ok(Some(opened)) => serve(&mut wire, BOARD, opened, &mut inputs, &pictures).await.map(|_| ()),
                            other => other.map(|_| ()),
                        };
                        pictures.close();
                        served
                    },
                    peer(Peer(BufReader::new(server)), send, receive),
                )
                .await
                .0
            },
            async {
                Timer::after(Duration::from_secs(4)).await;
                panic!("surface exchange did not complete");
            },
        )
        .await
    })
}

async fn picture(output: &Receiver<Output>) -> Picture {
    let Ok(Output::Picture(picture)) = output.recv().await else {
        panic!("expected a surface picture");
    };
    picture
}

fn dialog_data(stream: &str, id: &str, kind: &str) -> Value {
    json!({"stream": stream, "dialog": id, "kind": kind, "origin": "example.test", "message": "A page asked."})
}

async fn shown_dialog(output: &Receiver<Output>, id: &str, kind: DialogKind) {
    let Ok(Output::Dialog(dialog)) = output.recv().await else {
        panic!("expected dialog {id}");
    };
    assert_eq!(dialog, Dialog { id: id.into(), kind, origin: "example.test".into(), message: "A page asked.".into() });
}

fn answer(send: &Sender<Input>, id: &str, accept: bool, text: Option<&str>) {
    let value = if !accept { AnswerValue::Cancel } else {
        text.map_or(AnswerValue::Accept, |text| AnswerValue::Text(text.into()))
    };
    send_answer(send, id, value);
}

fn send_answer(send: &Sender<Input>, id: &str, value: AnswerValue) {
    send.try_send(Input::Answer(Answer { dialog: id.into(), value })).unwrap();
}

fn frame(seq: u64, format: &str, w: u32, h: u32, bytes: &[u8]) -> Value {
    json!({
        "stream": STREAM, "seq": seq, "input": 0, "size": {"w": 80, "h": 40},
        "scale": 1.5, "format": format, "data": STANDARD.encode(bytes), "width": w, "height": h,
        "back": false, "forward": false, "loading": false
    })
}

fn jpeg(seq: u64) -> Value {
    let mut jpeg = Vec::new();
    JpegEncoder::new(&mut jpeg)
        .encode(&[220, 24, 18].repeat(64), 8, 8, ExtendedColorType::Rgb8)
        .unwrap();
    let mut data = frame(seq, "jpeg", 8, 8, &jpeg);
    data["canvas"] = json!({"w": 16, "h": 16});
    data
}

fn png(seq: u64) -> Value {
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(&[200, 50, 20, 255], 1, 1, ExtendedColorType::Rgba8)
        .unwrap();
    frame(seq, "png", 1, 1, &png)
}

fn refinement() -> Vec<u8> {
    let mut packet = IDR.to_vec();
    // One filler NAL makes the valid IDR cross the 16 KiB transport boundary.
    packet.extend_from_slice(&(16_384u32).to_be_bytes());
    packet.push(0x0c);
    packet.resize(packet.len() + 16_382, 0xff);
    packet.push(0x80);
    packet
}

fn part(seq: u64, packet: &[u8], offset: usize) -> Value {
    let end = (offset + 16_384).min(packet.len());
    let mut data = frame(seq, "h264", 32, 18, &packet[offset..end]);
    data["refresh"] = json!(true);
    data["offset"] = json!(offset);
    data["total"] = json!(packet.len());
    data
}

async fn input(peer: &mut Peer, start: u64, count: usize) -> Value {
    let call = peer.call("surface.input").await;
    assert_eq!(call["params"]["stream"], STREAM);
    let events = call["params"]["events"].as_array().unwrap();
    assert_eq!(events.len(), count);
    for (seq, event) in (start..).zip(events) {
        assert_eq!(
            *event,
            json!({"seq": seq, "kind": "text", "text": seq.to_string()})
        );
    }
    call
}

/// As many batches as may wait for their answers, of one event each.
async fn unanswered(peer: &mut Peer, send: &Sender<Input>) -> VecDeque<Value> {
    let mut calls = VecDeque::new();
    for seq in 1..=MAX_UNANSWERED {
        send.try_send(Input::Event(json!({"kind": "text", "text": seq.to_string()}))).unwrap();
        calls.push_back(input(peer, seq as u64, 1).await);
    }
    calls
}

#[test]
fn a_click_goes_at_once_and_after_the_moves_before_it() {
    exercise(|mut peer, send, output| async move {
        let zero = peer.open(&output).await;
        peer.reply(zero, json!({})).await;
        let mouse = |action: &str, x: u64| json!({"kind":"mouse", "action":action, "x":x, "y":0, "clicks":1, "mods":0});
        let put = |event| send.try_send(Input::Event(event)).unwrap();
        put(mouse("move", 1));
        let moved = peer.call("surface.input").await;
        put(mouse("move", 2));
        put(mouse("move", 3));
        while !send.is_empty() {
            future::yield_now().await;
        }
        put(mouse("down", 3));
        let xs = |call: &Value| call["params"]["events"].as_array().unwrap().iter()
            .map(|event| (event["seq"].as_u64().unwrap(), event["action"].as_str().unwrap().to_owned(), event["x"].as_u64().unwrap()))
            .collect::<Vec<_>>();
        let down = peer.call("surface.input").await;
        assert_eq!(xs(&down), [(2, "move".into(), 2), (3, "move".into(), 3), (4, "down".into(), 3)], "the moves were not held for it");
        put(mouse("up", 3));
        let up = peer.call("surface.input").await;
        assert_eq!(xs(&up), [(5, "up".into(), 3)]);

        // Moves alone wait for all of it.
        put(mouse("move", 4));
        for (call, accepted) in [(moved, 1), (down, 3)] {
            peer.reply(call, json!({"accepted": accepted})).await;
        }
        put(mouse("move", 5));
        while !send.is_empty() {
            future::yield_now().await;
        }
        peer.reply(up, json!({"accepted": 1})).await;
        let moved = peer.call("surface.input").await;
        assert_eq!(xs(&moved), [(6, "move".into(), 4), (7, "move".into(), 5)]);
        send.close();
        peer.stop().await;
    }).unwrap();
}

#[test]
fn direct_frame_waits_for_paint_and_input_is_batched_in_order() {
    exercise(|mut peer, send, pictures| async move {
        let zero = peer.open(&pictures).await;
        peer.frame(jpeg(1)).await;
        let picture = picture(&pictures).await;
        assert_eq!(picture.size, [80.0, 40.0]);
        let pixel = &picture.image.as_bytes(0).unwrap()[..4];
        assert!(pixel[0] < 50 && pixel[2] > 180);
        let mut sent = unanswered(&mut peer, &send).await;
        peer.reply(zero, json!({})).await;
        picture.painted.send(true).await.unwrap();
        let ack = peer.ack(1).await;
        // However much comes meanwhile waits for one of them.
        for seq in 5..=133 {
            send.try_send(Input::Event(json!({"seq": 900, "kind": "text", "text": seq.to_string()})))
                .unwrap();
        }
        peer.reply(sent.pop_front().unwrap(), json!({"accepted": 1})).await;
        peer.reply(ack, json!({})).await;
        let full = input(&mut peer, 5, 128).await;
        peer.reply(full, json!({"accepted": 128})).await;
        let last = input(&mut peer, 133, 1).await;
        send.try_send(Input::Event(json!({"kind": "text", "text": "never send"})))
            .unwrap();
        send.close();
        peer.reply(last, json!({"accepted": 1})).await;
        peer.stop().await;
    })
    .unwrap();
}

#[test]
fn a_second_frame_waits_for_the_first_to_be_painted_and_a_third_is_too_many() {
    let error = exercise(|mut peer, _send, pictures| async move {
        let zero = peer.open(&pictures).await;
        peer.reply(zero, json!({})).await;
        peer.frame(jpeg(1)).await;
        peer.frame(png(2)).await;
        let first = picture(&pictures).await;
        assert_eq!(first.image.size(0).width, DevicePixels(8));
        // It has read the second one, or it would not answer this.
        peer.dialog("unknown", "unknown", None).await;
        let dismissed = peer.answer("unknown", false, None).await;
        peer.reply(dismissed, json!({})).await;
        assert!(pictures.is_empty(), "a picture took the place of one that was not painted yet");
        first.painted.send(true).await.unwrap();
        let ack = peer.ack(1).await;
        peer.reply(ack, json!({})).await;
        let second = picture(&pictures).await;
        assert_eq!(second.image.size(0).width, DevicePixels(1));
        peer.frame(png(3)).await;
        second.painted.send(true).await.unwrap();
        let ack = peer.ack(2).await;
        peer.reply(ack, json!({})).await;
        let _third = picture(&pictures).await;
        peer.frame(png(4)).await;
        peer.frame(png(5)).await;
        let stop = peer.stopping(&pictures).await;
        peer.reply(stop, json!({"stopped": true})).await;
        peer.eof().await;
    }).unwrap_err();
    assert!(matches!(error, TransportError::InvalidReply(_)), "{error}");
}

#[test]
fn a_page_that_did_not_load_is_told_with_the_same_picture_and_hosts_and_viewers_may_differ_in_age() {
    exercise(|mut peer, send, pictures| async move {
        let zero = peer.open(&pictures).await;
        peer.reply(zero, json!({})).await;
        let failed = json!({"url": "http://localhost:54545/callback", "reason": "connection refused", "retry": 4});
        let state = |trouble: Option<&str>, loading| PageState {
            url: trouble.map(|_| "http://localhost:54545/callback".into()), trouble: trouble.map(str::to_owned), loading, ..Default::default()
        };
        // A host before the field sends the first one, and one after it something that this viewer does not know.
        for (index, (failed, loading, page)) in [
            (None, false, None),
            (Some(&failed), false, Some(state(Some("connection refused · trying again in 4 s"), false))),
            (Some(&failed), true, Some(state(Some("trying again…"), true))),
            (Some(&json!({"url": "http://localhost:54545/callback", "reason": "timed out", "since": 3})), false, Some(state(Some("timed out"), false))),
            (None, false, Some(state(None, false))),
        ].into_iter().enumerate() {
            let seq = index as u64 + 1;
            let mut frame = png(seq);
            frame["loading"] = json!(loading);
            frame["later"] = json!({"than": "this viewer"});
            if let Some(failed) = failed {
                frame["failed"] = failed.clone();
            }
            peer.frame(frame).await;
            picture(&pictures).await.painted.send(true).await.unwrap();
            if let Some(page) = page {
                assert!(matches!(pictures.recv().await, Ok(Output::Page(told)) if told == page), "frame {seq} did not tell of {page:?}");
            }
            let ack = peer.ack(seq).await;
            peer.reply(ack, json!({})).await;
        }
        send.close();
        peer.stop().await;
    })
    .unwrap();
}

#[test]
fn what_was_typed_before_a_page_did_not_load_does_not_reach_the_one_that_loads_at_once_after_it() {
    exercise(|mut peer, send, pictures| async move {
        let zero = peer.open(&pictures).await;
        peer.reply(zero, json!({})).await;
        let first = unanswered(&mut peer, &send).await;
        // Nobody answers what is pasted, so what is typed after it waits.
        send.try_send(Input::Paste(Box::pin(std::future::pending()))).unwrap();
        while !send.is_empty() {
            Timer::after(Duration::from_millis(5)).await;
        }
        send.try_send(Input::Event(json!({"kind": "text", "text": "typed"}))).unwrap();
        let mut failed = png(1);
        failed["failed"] = json!({"url": "http://localhost:54545/callback", "reason": "connection refused"});
        peer.frame(failed).await;
        peer.frame(png(2)).await;
        let trouble = async |shown: bool| {
            let picture = picture(&pictures).await;
            let Ok(Output::Page(page)) = pictures.recv().await else { panic!("a picture came without what its page is") };
            assert_eq!(page.trouble.is_none(), shown);
            picture
        };
        let hidden = trouble(false).await;
        for call in first {
            peer.reply(call, json!({"accepted": 1})).await;
        }
        assert!(future::or(async { Some(pictures.recv().await) }, async { Timer::after(Duration::from_millis(50)).await; None }).await.is_none(),
            "the message goes before the page is there");
        hidden.painted.send(true).await.unwrap();
        let ack = peer.ack(1).await;
        peer.reply(ack, json!({})).await;
        trouble(true).await.painted.send(true).await.unwrap();
        let ack = peer.ack(2).await;
        peer.reply(ack, json!({})).await;
        send.try_send(Input::Event(json!({"kind": "command", "name": "stop"}))).unwrap();
        let call = peer.call("surface.input").await;
        assert_eq!(call["params"]["events"], json!([{"seq": MAX_UNANSWERED + 1, "kind": "command", "name": "stop"}]));
        peer.reply(call, json!({"accepted": 1})).await;
        send.close();
        peer.stop().await;
    }).unwrap();
}

#[test]
fn a_paste_does_not_reach_a_page_that_did_not_load_while_its_picture_waits() {
    exercise(|mut peer, send, pictures| async move {
        let zero = peer.open(&pictures).await;
        peer.reply(zero, json!({})).await;
        peer.frame(png(1)).await;
        let shown = picture(&pictures).await;
        let (clipboard, read) = smol::channel::bounded::<()>(1);
        send.try_send(Input::Paste(Box::pin(async move {
            read.recv().await.ok()?;
            Some(Clip { text: Some("pasted".into()), ..Clip::default() })
        }))).unwrap();
        while !send.is_empty() {
            Timer::after(Duration::from_millis(5)).await;
        }
        let mut failed = png(2);
        failed["failed"] = json!({"url": "http://localhost:54545/callback", "reason": "connection refused"});
        peer.frame(failed).await;
        // What comes after the frame has arrived, so the frame has too.
        peer.dialog("dlg_after", "confirm", None).await;
        shown_dialog(&pictures, "dlg_after", DialogKind::Confirm).await;
        peer.event("surface.notice", BOARD, json!({"stream": STREAM, "kind": "dialogClosed", "dialog": "dlg_after"})).await;
        assert!(matches!(pictures.recv().await, Ok(Output::DialogClosed(_))));
        let _ = clipboard.try_send(());
        send.try_send(Input::Event(json!({"kind": "command", "name": "stop"}))).unwrap();
        let call = peer.call("surface.input").await;
        assert_eq!(call["params"]["events"], json!([{"seq": 1, "kind": "command", "name": "stop"}]));
        peer.reply(call, json!({"accepted": 1})).await;
        shown.painted.send(true).await.unwrap();
        let ack = peer.ack(1).await;
        peer.reply(ack, json!({})).await;
        drop(picture(&pictures).await);
        send.close();
        peer.stop().await;
    }).unwrap();
}

#[test]
fn a_sign_in_code_stays_on_the_machine_that_draws_the_page() {
    for (url, bare) in [
        ("http://localhost:54545/callback?code=secret&state=secret#secret", "http://localhost:54545/callback"),
        ("https://secret:secret@example.com:8443?code=secret", "https://example.com:8443"),
        ("https://example.com/a@b/#secret", "https://example.com/a@b/"),
        ("http://[::1]:3000/", "http://[::1]:3000/"),
        ("file:///home/secret/plan.html?secret", "file:///plan.html"),
        ("file:///home/secret/plans/", "file:///plans"),
        ("data:text/html,secret", "data:"),
        ("data:text/plain;base64,bad://secret", "data:"),
        ("data://secret/secret", "data:"),
        ("blob:https://example.com/secret", "blob:"),
    ] {
        assert_eq!(Failed::new(url, "").url, bare);
    }
}

#[test]
fn only_known_words_leave_the_machine_that_draws_the_page() {
    for known in ["", "connection refused", "timed out", ELSEWHERE] {
        assert_eq!(Failed::new("http://localhost/", known).reason, known);
    }
    for own in ["Warning: Identity file /home/secret/.ssh/key not accessible", "too many redirects"] {
        assert_eq!(Failed::new("http://localhost/", own).reason, "did not load");
    }
}

#[test]
fn what_was_typed_and_not_sent_yet_does_not_reach_a_page_that_did_not_load() {
    exercise(|mut peer, send, pictures| async move {
        let zero = peer.open(&pictures).await;
        peer.reply(zero, json!({})).await;
        // As many batches as may go have no answer yet, so what comes after them waits.
        let first = unanswered(&mut peer, &send).await;
        let (clipboard, read) = smol::channel::bounded::<()>(1);
        let up = |code| json!({"kind": "key", "action": "up", "code": code});
        let (cancel, stop) = (json!({"kind": "compose", "text": "", "start": 0, "length": 0}), json!({"kind": "command", "name": "stop"}));
        let (copied, copy) = smol::channel::bounded(1);
        for event in [
            Input::Event(json!({"kind": "key", "action": "down", "code": 0})),
            Input::Event(json!({"kind": "text", "text": "typed"})),
            Input::Event(up(0)),
            Input::Copy(copied.clone()),
            Input::Paste(Box::pin(async move {
                let _ = read.recv().await;
                Some(Clip { text: Some("pasted".into()), ..Clip::default() })
            })),
        ] {
            send.try_send(event).unwrap();
        }
        while !send.is_empty() {
            Timer::after(Duration::from_millis(5)).await;
        }
        // The paste holds up what comes now, until after the page did not load.
        for event in [
            Input::Event(json!({"kind": "key", "action": "down", "code": 1})),
            Input::Event(json!({"kind": "compose", "text": "late", "start": 0, "length": 4})),
            Input::Copy(copied),
            Input::Paste(Box::pin(async { Some(Clip { text: Some("late".into()), ..Clip::default() }) })),
            Input::Event(cancel.clone()),
            Input::Event(up(1)),
        ] {
            send.try_send(event).unwrap();
        }
        let mut frame = png(1);
        frame["failed"] = json!({"url": "http://localhost:54545/callback", "reason": "connection refused"});
        peer.frame(frame).await;
        picture(&pictures).await.painted.send(true).await.unwrap();
        let shown = peer.call("surface.ack").await;
        peer.reply(shown, json!({})).await;
        let _ = clipboard.try_send(());
        send.try_send(Input::Event(stop.clone())).unwrap();
        for call in first {
            peer.reply(call, json!({"accepted": 1})).await;
        }
        let mut sent = Vec::new();
        while sent.last().is_none_or(|event: &Value| event["name"] != "stop") {
            let call = peer.call("surface.input").await;
            let events = call["params"]["events"].as_array().unwrap().clone();
            peer.reply(call, json!({"accepted": events.len()})).await;
            sent.extend(events);
        }
        for event in &mut sent {
            event.as_object_mut().unwrap().remove("seq");
        }
        assert_eq!(sent, [up(0), cancel, up(1), stop]);
        assert!(copy.recv().await.is_err(), "a page that nobody sees was copied from");
        send.close();
        peer.stop().await;
    }).unwrap();
}

#[test]
fn refresh_receipts_include_final_chunk_and_do_not_grant_frame_credit() {
    exercise(|mut peer, send, pictures| async move {
        let zero = peer.open(&pictures).await;
        let packet = refinement();
        peer.frame(part(1, &packet, 0)).await;
        peer.reply(zero, json!({})).await;
        let first = peer.progress(1, 0).await;
        peer.frame(part(1, &packet, 16_384)).await;
        let final_part = peer.progress(1, 16_384).await;
        peer.reply(first, json!({})).await;
        peer.reply(final_part, json!({})).await;
        let first_picture = picture(&pictures).await;
        assert_eq!(first_picture.image.size(0).width, DevicePixels(32));
        assert_eq!(first_picture.image.size(0).height, DevicePixels(18));
        send.try_send(Input::Event(json!({"kind": "text", "text": "1"}))).unwrap();
        let first = input(&mut peer, 1, 1).await;
        assert!(
            first_picture.painted.is_closed(),
            "input did not retire the unpainted refresh"
        );
        let mut replacement = png(3);
        replacement["supersedes"] = json!(1);
        peer.frame(replacement).await;
        let picture = picture(&pictures).await;
        assert_eq!(picture.image.as_bytes(0), Some(&[20, 50, 200, 255][..]));
        picture.painted.send(true).await.unwrap();
        let ack = peer.ack(3).await;
        peer.reply(first, json!({"accepted": 1})).await;
        peer.reply(ack, json!({})).await;
        send.close();
        peer.stop().await;
    })
    .unwrap();
}

#[test]
fn notice_and_open_refusal_end_the_receiver() {
    let error = exercise(|mut peer, send, pictures| async move {
        let zero = peer.open(&pictures).await;
        peer.frame(png(1)).await;
        peer.reply(zero, json!({})).await;
        let picture = picture(&pictures).await;
        peer.send(json!({"event": "surface.notice", "board": BOARD, "data": {
            "stream": STREAM, "kind": "closed", "reason": "drawer disconnected"
        }}))
        .await;
        let stop = peer.stopping(&pictures).await;
        assert!(picture.painted.is_closed());
        drop(send);
        peer.reply(stop, json!({"stopped": true})).await;
        peer.eof().await;
    })
    .unwrap_err();
    assert!(matches!(error, TransportError::Server { code, .. } if code == "unavailable"));

    let error = exercise(|mut peer, send, output| async move {
        let open = peer.opening().await;
        peer.send(json!({"id": open["id"], "ok": false, "error": {
            "code": "method_not_found", "message": "no surface support"
        }}))
        .await;
        peer.eof().await;
        drop(send);
        assert!(output.recv().await.is_err());
    })
    .unwrap_err();
    assert!(matches!(error, TransportError::Server { code, .. } if code == "method_not_found"));
}

#[test]
fn closing_before_open_replies_disconnects_without_sending_input() {
    exercise(|mut peer, send, _pictures| async move {
        let _open = peer.opening().await;
        send.try_send(Input::Event(json!({"kind": "text", "text": "never send"})))
            .unwrap();
        send.close();
        peer.eof().await;
    })
    .unwrap();
}

#[test]
fn undeclared_sequence_gap_stops_without_displaying_the_frame() {
    let error = exercise(|mut peer, send, pictures| async move {
        let zero = peer.open(&pictures).await;
        peer.reply(zero, json!({})).await;
        peer.frame(png(2)).await;
        peer.stop().await;
        assert!(pictures.try_recv().is_err());
        drop(send);
    })
    .unwrap_err();
    assert!(matches!(error, TransportError::InvalidReply(_)));
}

#[test]
fn clipboard_commands_use_local_text_and_return_the_page_selection() {
    exercise(|mut peer, send, pictures| async move {
        let zero = peer.open(&pictures).await;
        peer.reply(zero, json!({})).await;
        let (read, clipboard) = bounded(1);
        send.try_send(Input::Paste(Box::pin(async move { clipboard.recv().await.ok() }))).unwrap();
        let (reply, copied) = bounded(1);
        send.try_send(Input::Copy(reply)).unwrap();
        peer.frame(png(1)).await;
        picture(&pictures).await.painted.send(true).await.unwrap();
        let ack = peer.ack(1).await;
        peer.reply(ack, json!({})).await;
        assert!(read.try_send(Clip { text: Some("viewer clipboard\nsecond line".into()), ..Clip::default() }).is_ok());
        let paste = peer.call("surface.input").await;
        assert_eq!(paste["params"]["events"], json!([
            {"seq":1, "kind":"command", "name":"paste", "text":"viewer clipboard\nsecond line"}
        ]));
        peer.reply(paste, json!({"accepted":1})).await;
        let copy = peer.call("surface.input").await;
        assert_eq!(copy["params"]["events"], json!([{"seq":2, "kind":"command", "name":"copy"}]));
        peer.reply(copy, json!({"accepted":1, "text":"page selection"})).await;
        assert_eq!(copied.recv().await.unwrap(), "page selection");
        send.close();
        peer.stop().await;
    }).unwrap();
}

/// Runs `test` with the link to a host, and what it accepts.
fn hosting<F: Future<Output = ()>>(test: impl FnOnce(Link, UnixListener) -> F) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("easl.sock");
    let host = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    smol::block_on(future::or(test(Link::Socket(socket), host.try_into().unwrap()), async {
        Timer::after(Duration::from_secs(4)).await;
        panic!("the streams did not get on");
    }));
}

/// Has a tile of `board` stream over `connections`. Its way in, what it is sent, and what ends once its slot is free.
fn streamed(connections: &Connections, link: &Link, board: &str) -> (Sender<Input>, Receiver<Output>, Receiver<()>) {
    let (sender, input) = bounded(256);
    let (output, shown) = bounded(4);
    let (finish, done) = bounded(1);
    let request = Request { board: board.into(), tile: TILE.into(), scale: 1.5, input, sender: sender.clone(), output, finish };
    let (connections, link) = (connections.clone(), link.clone());
    smol::spawn(async move { connections.stream(&link, request).await }).detach();
    (sender, shown, done)
}

async fn accepted(host: &UnixListener) -> Peer {
    Peer(BufReader::new(host.accept().await.unwrap().0))
}

impl Peer {
    /// Its viewer leaves the page whose way in is `input`.
    async fn left(&mut self, input: Sender<Input>, done: Receiver<()>) {
        input.close();
        let stop = self.call("surface.stop").await;
        self.reply(stop, json!({"stopped": true})).await;
        assert!(done.recv().await.is_err());
    }
}

#[test]
fn the_next_page_opens_over_the_connection_of_the_one_before() {
    hosting(|link, host| async move {
        let connections = Connections::default();
        let (input, shown, done) = streamed(&connections, &link, BOARD);
        let mut peer = accepted(&host).await;
        let zero = peer.open(&shown).await;
        peer.reply(zero, json!({})).await;
        peer.left(input, done).await;

        // One of the same board opens at once, and what comes late of the one before is not its own.
        let (input, shown, done) = streamed(&connections, &link, BOARD);
        let open = peer.call("surface.stream").await;
        peer.frame(png(1)).await;
        peer.reply(open, json!({"stream": "str_second", "size": {"w": 80, "h": 40}, "scale": 1.5})).await;
        for _ in 0..2 {
            let zero = peer.call("surface.ack").await;
            assert_eq!(zero["params"], json!({"stream": "str_second", "frame": 0}));
            peer.reply(zero, json!({})).await;
        }
        assert!(matches!(shown.recv().await, Ok(Output::ScrollGestures(false))));
        peer.left(input, done).await;
        assert!(shown.recv().await.is_err(), "a page shows the picture of another");

        // One of another board has its own: a host may have the same tile on both, and never forgets a subscription.
        let (_input, _shown, _done) = streamed(&connections, &link, "brd_other");
        assert_eq!(accepted(&host).await.call("events.subscribe").await["params"]["board"], "brd_other");
        let (_input, _shown, _done) = streamed(&connections, &link, BOARD);
        peer.call("surface.stream").await;
    });
}

#[test]
fn a_page_that_a_waiting_connection_cannot_open_has_a_new_one() {
    hosting(|link, host| async move {
        let connections = Connections::default();
        let (input, shown, done) = streamed(&connections, &link, BOARD);
        let mut peer = accepted(&host).await;
        let zero = peer.open(&shown).await;
        peer.reply(zero, json!({})).await;
        peer.left(input, done).await;

        let refusal = |open: Value, code: &str| json!({"id": open["id"], "ok": false, "error": {"code": code, "message": "no"}});
        // The host has opened the board anew, which this connection does not hear.
        let (input, shown, done) = streamed(&connections, &link, BOARD);
        let open = peer.call("surface.stream").await;
        peer.send(refusal(open, "invalid_params")).await;
        peer.eof().await;
        let mut peer = accepted(&host).await;
        let zero = peer.open(&shown).await;
        peer.reply(zero, json!({})).await;
        peer.left(input, done).await;

        // The connection has gone.
        drop(peer);
        let (input, shown, done) = streamed(&connections, &link, BOARD);
        let mut peer = accepted(&host).await;
        let zero = peer.open(&shown).await;
        peer.reply(zero, json!({})).await;
        peer.left(input, done).await;

        // No machine draws the page: nobody is asked twice.
        let (_input, shown, _done) = streamed(&connections, &link, BOARD);
        let open = peer.call("surface.stream").await;
        peer.send(refusal(open, "unavailable")).await;
        assert!(shown.recv().await.is_err());
    });
}

#[test]
fn a_connection_that_owes_an_answer_or_is_not_needed_ends() {
    hosting(|link, host| async move {
        let connections = Connections::default();
        let (input, shown, done) = streamed(&connections, &link, BOARD);
        let mut peer = accepted(&host).await;
        let _unanswered = peer.open(&shown).await;
        peer.left(input, done).await;
        peer.eof().await;

        let mut peers = Vec::new();
        for _ in 0..=WAITING {
            let page = streamed(&connections, &link, BOARD);
            let mut peer = accepted(&host).await;
            let zero = peer.open(&page.1).await;
            peer.reply(zero, json!({})).await;
            peers.push((peer, page));
        }
        let mut waiting = Vec::new();
        for (mut peer, (input, _, done)) in peers {
            peer.left(input, done).await;
            waiting.push(peer);
        }
        waiting[0].eof().await;
        assert_eq!(connections.0.lock().unwrap().iter().filter(|waiting| !waiting.next.is_closed()).count(), WAITING);
        connections.end().await;
        for mut peer in waiting {
            peer.eof().await;
        }
    });
}

#[test]
fn closing_with_a_full_batch_stops_even_without_the_outstanding_input_reply() {
    exercise(|mut peer, send, pictures| async move {
        let zero = peer.open(&pictures).await;
        peer.reply(zero, json!({})).await;
        let _sent = unanswered(&mut peer, &send).await;
        for _ in 0..MAX_INPUT {
            send.try_send(Input::Event(json!({"kind":"text", "text":"never send"}))).unwrap();
        }
        while !send.is_empty() {
            future::yield_now().await;
        }
        send.close();
        let stop = peer.stopping(&pictures).await;
        peer.reply(stop, json!({"stopped": true})).await;
        peer.eof().await;
    }).unwrap();
}

#[test]
fn rejects_each_oversized_raster_axis_and_oversized_canvas() {
    for (width, height, canvas) in [
        (4_000_000, 1, None),
        (1, 4_000_000, None),
        (16, 16, Some(json!({"w": 1, "h": MAX_EDGE + 1}))),
    ] {
        let mut data = frame(1, "png", width, height, &[1]);
        data["canvas"] = json!(canvas);
        let data = data.to_string();
        let parsed: Frame<'_> = serde_json::from_str(&data).unwrap();
        assert!(matches!(parsed.info(), Err(TransportError::InvalidReply(_))));
    }
    let bound = frame(1, "png", MAX_EDGE, 1, &[1]).to_string();
    let frame: Frame<'_> = serde_json::from_str(&bound).unwrap();
    assert!(frame.info().is_ok());
}

#[test]
fn failed_paint_stops_without_returning_credit_for_first_or_later_frame() {
    for failed in [1, 2] {
        exercise(|mut peer, _send, pictures| async move {
            let zero = peer.open(&pictures).await;
            peer.reply(zero, json!({})).await;
            for seq in 1..=failed {
                peer.frame(png(seq)).await;
                let picture = picture(&pictures).await;
                picture.painted.try_send(seq != failed).unwrap();
                picture.painted.close();
                if seq != failed {
                    let ack = peer.ack(seq).await;
                    peer.reply(ack, json!({})).await;
                }
            }
            peer.stop().await;
        }).unwrap();
    }
}

#[test]
fn scroll_handoff_is_negotiated_filtered_and_legacy_safe() {
    for capability in [None, Some(false), Some(true)] {
        exercise(|mut peer, send, output| async move {
            let zero = peer.open_with(capability).await;
            peer.reply(zero, json!({})).await;
            let capable = capability == Some(true);
            assert!(matches!(output.recv().await, Ok(Output::ScrollGestures(value)) if value == capable));
            let scroll = json!({
                "kind": "scroll", "x": 10, "y": 20, "dx": 0, "dy": -8,
                "precise": true, "phase": 1, "momentum": 0, "mods": 0, "gesture": 17
            });
            send.try_send(Input::Event(scroll.clone())).unwrap();
            let call = peer.call("surface.input").await;
            let mut expected = scroll;
            expected["seq"] = json!(1);
            if !capable {
                expected.as_object_mut().unwrap().remove("gesture");
            }
            assert_eq!(call["params"], json!({"stream": STREAM, "events": [expected]}));
            for (board, stream, gesture) in [
                ("brd_other", STREAM, json!(17)),
                (BOARD, "str_stale", json!(17)),
                (BOARD, "", json!(17)),
                (BOARD, STREAM, json!(0)),
                (BOARD, STREAM, json!(MAX_INTEGER + 1)),
                (BOARD, STREAM, json!(1.5)),
                (BOARD, STREAM, json!(MAX_INTEGER)),
            ] {
                peer.event("surface.scrollUnhandled", board, json!({"stream": stream, "gesture": gesture})).await;
            }
            peer.event("surface.notice", BOARD, json!({"stream":STREAM,"kind":"refused","reason":"menu"})).await;
            assert!(matches!(output.recv().await, Ok(Output::Notice(_))));
            for _ in 0..2 {
                peer.event("surface.scrollUnhandled", BOARD, json!({"stream":STREAM,"gesture":17})).await;
            }
            if capable {
                assert!(matches!(output.recv().await, Ok(Output::ScrollUnhandled(17))));
                send.try_send(Input::ScrollEnd([
                    json!({"kind":"scroll", "x":10, "y":20, "dx":0, "dy":-3, "precise":true,
                        "phase":0, "momentum":4, "mods":0, "gesture":17}),
                    json!({"kind":"scroll", "x":10, "y":20, "dx":0, "dy":0, "precise":true,
                        "phase":0, "momentum":8, "mods":0, "gesture":17}),
                ])).unwrap();
            }
            let horizontal = json!({
                "kind":"scroll", "x":10, "y":20, "dx":40, "dy":0,
                "precise":true, "phase":1, "momentum":0, "mods":0, "gesture":MAX_INTEGER
            });
            send.try_send(Input::Event(horizontal.clone())).unwrap();
            peer.reply(call, json!({"accepted": 1})).await;
            let call = peer.call("surface.input").await;
            let mut expected = horizontal;
            expected["seq"] = json!(2);
            if !capable {
                expected.as_object_mut().unwrap().remove("gesture");
            }
            assert_eq!(call["params"], json!({"stream":STREAM, "events":[expected]}));
            peer.event("surface.scrollUnhandled", BOARD, json!({"stream": STREAM, "gesture": 17})).await;
            peer.event("surface.scrollUnhandled", BOARD, json!({"stream": STREAM, "gesture": MAX_INTEGER})).await;
            peer.reply(call, json!({"accepted":1})).await;
            peer.dialog("dlg_next", "alert", None).await;
            if capable {
                assert!(matches!(output.recv().await, Ok(Output::ScrollUnhandled(MAX_INTEGER))));
            }
            shown_dialog(&output, "dlg_next", DialogKind::Alert).await;
            send.close();
            peer.stop().await;
        }).unwrap();
    }
}

#[test]
fn scroll_end_pair_stays_adjacent_at_the_wire_batch_boundary() {
    for capability in [None, Some(true)] {
        exercise(|mut peer, send, output| async move {
            let open = peer.open_with(capability).await;
            peer.reply(open, json!({})).await;
            assert!(matches!(output.recv().await, Ok(Output::ScrollGestures(_))));
            let mut sent = unanswered(&mut peer, &send).await;
            let last = MAX_UNANSWERED + MAX_INPUT - 1;
            for seq in MAX_UNANSWERED + 1..=last {
                send.try_send(Input::Event(json!({"kind":"text", "text":seq.to_string()}))).unwrap();
            }
            let pair = [(4, -3), (8, 0)].map(|(phase, dy)| json!({
                "kind":"scroll", "x":10, "y":20, "dx":0, "dy":dy, "precise":true,
                "phase":phase, "momentum":0, "mods":0, "gesture":17
            }));
            send.try_send(Input::ScrollEnd(pair.clone())).unwrap();
            send.try_send(Input::Event(json!({"kind":"text", "text":"after"}))).unwrap();

            peer.reply(sent.pop_front().unwrap(), json!({"accepted":1})).await;
            let prefix = input(&mut peer, MAX_UNANSWERED as u64 + 1, MAX_INPUT - 1).await;
            peer.reply(prefix, json!({"accepted": MAX_INPUT - 1})).await;
            let end = peer.call("surface.input").await;
            let [motion, terminal] = pair.map(|mut event| {
                event["seq"] = json!(last + if event["phase"] == 4 { 1 } else { 2 });
                if capability.is_none() {
                    event.as_object_mut().unwrap().remove("gesture");
                }
                event
            });
            assert_eq!(end["params"], json!({"stream": STREAM, "events": [
                motion, terminal, {"kind":"text", "text":"after", "seq":last + 3}
            ]}));
            peer.reply(end, json!({"accepted":3})).await;
            send.close();
            peer.stop().await;
        }).unwrap();
    }
}

#[test]
fn dialog_answer_passes_a_blocked_input_reply_and_preserves_queued_input() {
    exercise(|mut peer, send, output| async move {
        let zero = peer.open(&output).await;
        peer.reply(zero, json!({})).await;
        let mut blocked = unanswered(&mut peer, &send).await;
        for seq in 5..=132 {
            send.try_send(Input::Event(json!({"kind":"text", "text":seq.to_string()}))).unwrap();
        }
        while !send.is_empty() {
            future::yield_now().await;
        }
        peer.dialog("dlg_alert", "alert", None).await;
        shown_dialog(&output, "dlg_alert", DialogKind::Alert).await;
        send.try_send(Input::Event(json!({"kind":"text", "text":"133"}))).unwrap();
        answer(&send, "dlg_stale", true, None);
        answer(&send, "dlg_alert", true, None);
        let reply = peer.answer("dlg_alert", true, None).await;
        peer.reply(reply, json!({})).await;
        peer.reply(blocked.pop_front().unwrap(), json!({"accepted": 1})).await;
        let full = input(&mut peer, 5, 128).await;
        peer.reply(full, json!({"accepted": 128})).await;
        let last = input(&mut peer, 133, 1).await;
        peer.reply(last, json!({"accepted": 1})).await;
        send.close();
        peer.stop().await;
    }).unwrap();
}

#[test]
fn dialog_scope_close_race_and_prompt_cancellation_keep_the_stream_usable() {
    exercise(|mut peer, send, output| async move {
        let open = peer.opening().await;
        peer.event("surface.dialog", BOARD, dialog_data("str_stale", "dlg_wrong", "alert")).await;
        peer.dialog("dlg_confirm", "confirm", None).await;
        peer.reply(open, json!({"stream": STREAM, "scrollGestures": true})).await;
        for _ in 0..2 {
            let zero = peer.ack(0).await;
            peer.reply(zero, json!({})).await;
        }
        assert!(matches!(output.recv().await, Ok(Output::ScrollGestures(true))));
        shown_dialog(&output, "dlg_confirm", DialogKind::Confirm).await;
        for (board, stream) in [("brd_other", STREAM), (BOARD, "str_stale")] {
            peer.event("surface.dialog", board, dialog_data(stream, "dlg_wrong", "login")).await;
            peer.event("surface.notice", board, json!({"stream":stream, "kind":"closed"})).await;
            peer.event("surface.notice", board, json!({"stream":stream, "kind":"dialogClosed", "dialog":"dlg_confirm"})).await;
        }
        peer.dialog("", "confirm", None).await;
        peer.event("surface.notice", BOARD, json!({"stream":STREAM, "kind":"dialogClosed", "dialog":""})).await;
        peer.event("surface.notice", BOARD, json!({"stream":STREAM, "kind":"dialogClosed", "dialog":3})).await;
        answer(&send, "dlg_confirm", false, None);
        let confirm = peer.answer("dlg_confirm", false, None).await;
        peer.event("surface.notice", BOARD, json!({"stream":STREAM, "kind":"dialogClosed", "dialog":"dlg_confirm"})).await;
        peer.send(json!({"id":confirm["id"], "ok":false, "error":{"code":"not_found", "message":"already closed"}})).await;
        assert!(matches!(output.recv().await, Ok(Output::DialogClosed(id)) if id == "dlg_confirm"));

        peer.dialog("dlg_prompt", "prompt", Some("starting value")).await;
        shown_dialog(&output, "dlg_prompt", DialogKind::Prompt("starting value".into())).await;
        answer(&send, "dlg_prompt", true, Some(""));
        let prompt = peer.answer("dlg_prompt", true, Some("")).await;
        peer.reply(prompt, json!({})).await;

        peer.dialog("dlg_closed", "prompt", None).await;
        shown_dialog(&output, "dlg_closed", DialogKind::Prompt(String::new())).await;
        peer.event("surface.notice", BOARD, json!({"stream":STREAM, "kind":"dialogClosed", "dialog":"dlg_closed"})).await;
        assert!(matches!(output.recv().await, Ok(Output::DialogClosed(id)) if id == "dlg_closed"));
        answer(&send, "dlg_closed", true, Some("too late"));

        peer.dialog("dlg_cancel", "prompt", None).await;
        shown_dialog(&output, "dlg_cancel", DialogKind::Prompt(String::new())).await;
        answer(&send, "dlg_cancel", false, Some("discarded"));
        let cancel = peer.answer("dlg_cancel", false, None).await;
        peer.reply(cancel, json!({})).await;

        peer.dialog("unknown", "unknown", None).await;
        let dismissed = peer.answer("unknown", false, None).await;
        peer.reply(dismissed, json!({})).await;
        peer.frame(png(1)).await;
        picture(&output).await.painted.send(true).await.unwrap();
        let ack = peer.ack(1).await;
        peer.reply(ack, json!({})).await;
        send.close();
        peer.stop().await;
    }).unwrap();
}

#[test]
fn login_select_and_file_answers_use_exclusive_fields_and_retry_invalid_params() {
    exercise(|mut peer, send, output| async move {
        let zero = peer.open(&output).await;
        peer.reply(zero, json!({})).await;
        peer.dialog("dlg_login", "login", None).await;
        shown_dialog(&output, "dlg_login", DialogKind::Login(String::new())).await;
        send_answer(&send, "dlg_login", AnswerValue::Login {
            user: "名".into(), password: Secret::new("🦀\u{1}\"".into()),
        });
        let login = peer.call("surface.answer").await;
        assert_eq!(login["params"], json!({
            "stream": STREAM, "dialog": "dlg_login", "accept": true, "user": "名", "password": "🦀\u{1}\""
        }));
        peer.send(json!({"id":login["id"], "ok":false, "error":{"code":"invalid_params", "message":"retry"}})).await;
        assert!(matches!(output.recv().await, Ok(Output::DialogAnswered { id, outcome: AnswerOutcome::InvalidParams }) if id == "dlg_login"));
        send_answer(&send, "dlg_login", AnswerValue::Cancel);
        let cancel = peer.answer("dlg_login", false, None).await;
        peer.reply(cancel, json!({})).await;
        assert!(matches!(output.recv().await, Ok(Output::DialogAnswered { id, outcome: AnswerOutcome::Accepted }) if id == "dlg_login"));

        let mut select = dialog_data(STREAM, "dlg_select", "select");
        select["choices"] = json!(["First", "第二"]);
        select["selected"] = json!(1);
        select["anchor"] = json!([30, 40, 160, 24]);
        select["groups"] = json!([[0, 2, "Group"]]);
        select["disabled"] = json!([0]);
        peer.event("surface.dialog", BOARD, select).await;
        shown_dialog(&output, "dlg_select", DialogKind::Select(SelectMenu {
            choices: vec!["First".into(), "第二".into()], selected: Some(1), anchor: Some([30, 40, 160, 24]),
            groups: vec![(0, 2, "Group".into())], disabled: vec![0],
        })).await;
        send_answer(&send, "dlg_select", AnswerValue::Choice(1));
        let pick = peer.call("surface.answer").await;
        assert_eq!(pick["params"], json!({"stream": STREAM, "dialog": "dlg_select", "accept":true, "choice":1}));
        peer.send(json!({"id":pick["id"], "ok":false, "error":{"code":"invalid_params", "message":"retry"}})).await;
        assert!(matches!(output.recv().await, Ok(Output::DialogAnswered { id, outcome: AnswerOutcome::InvalidParams }) if id == "dlg_select"));
        send_answer(&send, "dlg_select", AnswerValue::Cancel);
        let cancel = peer.answer("dlg_select", false, None).await;
        peer.reply(cancel, json!({})).await;
        assert!(matches!(output.recv().await, Ok(Output::DialogAnswered { outcome: AnswerOutcome::Accepted, .. })));

        let mut file = dialog_data(STREAM, "dlg_file", "file");
        file["multiple"] = json!(true);
        file["accept"] = json!([".pdf", "image/*"]);
        peer.event("surface.dialog", BOARD, file).await;
        shown_dialog(&output, "dlg_file", DialogKind::File {
            multiple: true, accept: vec![".pdf".into(), "image/*".into()], take: Take::Contents,
        }).await;
        let files = || AnswerValue::Files(vec![SurfaceFile {
            name: "file.pdf".into(), mime: "application/pdf", modified: Some(2000), data: "YWJj".into(),
        }]);
        send_answer(&send, "dlg_file", files());
        let upload = peer.call("surface.answer").await;
        assert_eq!(upload["params"], json!({"stream": STREAM, "dialog": "dlg_file", "accept":true,
            "files":[{"name":"file.pdf","type":"application/pdf","modified":2000,"data":"YWJj"}]}));
        peer.send(json!({"id":upload["id"], "ok":false, "error":{"code":"unavailable", "message":"lost"}})).await;
        assert!(matches!(output.recv().await, Ok(Output::DialogAnswered { id, outcome: AnswerOutcome::Failed }) if id == "dlg_file"));

        peer.dialog("dlg_stale", "file", None).await;
        shown_dialog(&output, "dlg_stale", DialogKind::File { multiple: false, accept: vec![], take: Take::Contents }).await;
        peer.event("surface.notice", BOARD, json!({"stream":STREAM, "kind":"dialogClosed", "dialog":"dlg_stale"})).await;
        assert!(matches!(output.recv().await, Ok(Output::DialogClosed(id)) if id == "dlg_stale"));
        send_answer(&send, "dlg_stale", files());
        send.try_send(Input::Event(json!({"kind":"text", "text":"1"}))).unwrap();
        let next = input(&mut peer, 1, 1).await;
        peer.reply(next, json!({"accepted":1})).await;
        send.close();
        peer.stop().await;
    }).unwrap();
}

#[test]
fn download_and_refusal_notices_are_scoped_and_formatted() {
    exercise(|mut peer, send, output| async move {
        let zero = peer.open(&output).await;
        peer.reply(zero, json!({})).await;
        for (board, stream) in [("brd_other", STREAM), (BOARD, "str_wrong")] {
            peer.event("surface.notice", board, json!({"stream":stream,"kind":"refused","reason":"menu"})).await;
        }
        let name = "é".repeat(181);
        for (state, action) in [("running", "Downloading"), ("finished", "Saved"), ("failed", "Download failed"), ("other", "Download")] {
            peer.event("surface.notice", BOARD, json!({"stream":STREAM,"kind":"download","name":name,"reason":"can't\nsave","state":state})).await;
            let Ok(Output::Notice(notice)) = output.recv().await else { panic!("missing download notice") };
            assert_eq!(notice.line(Some("drawing.test")), format!("{action} on drawing.test: {}... (can't save)", "é".repeat(180)));
        }
        for (reason, line) in [
            ("menu", "Host blocked a context menu"),
            ("select", "Host blocked a select menu"),
            ("native upload", "The page's file picker could not be relayed."),
            ("folder upload", "Folder uploads aren't available on a streamed page."),
            ("upload in a frame", "Uploads from a frame aren't available on a streamed page."),
            ("media", "Host refused the camera or microphone"),
            ("certificate", "Host refused a client certificate"),
            ("app link", "Host refused an app link"),
            ("text input", "Host refused text input"),
            ("a new control", "Host refused this (a new control)"),
        ] {
            peer.event("surface.notice", BOARD, json!({"stream":STREAM,"kind":"refused","reason":reason})).await;
            let Ok(Output::Notice(notice)) = output.recv().await else { panic!("missing refusal notice") };
            assert_eq!(notice.line(Some("drawing.test")), line);
        }
        peer.event("surface.notice", BOARD, json!({"stream":STREAM,"kind":"newKind","dialog":"not_a_close"})).await;
        let Ok(Output::Notice(notice)) = output.recv().await else { panic!("missing fallback notice") };
        assert_eq!(notice.line(Some("drawing.test")), "Host notice (newKind)");
        send.close();
        peer.stop().await;
    }).unwrap();
}

#[test]
fn socket_eof_closes_the_output_with_a_dialog_open() {
    let error = exercise(|mut peer, _send, output| async move {
        let zero = peer.open(&output).await;
        peer.reply(zero, json!({})).await;
        peer.dialog("dlg_pending", "alert", None).await;
        shown_dialog(&output, "dlg_pending", DialogKind::Alert).await;
        drop(peer);
        assert!(output.recv().await.is_err());
    }).unwrap_err();
    assert!(matches!(error, TransportError::Io { source, .. } if source.kind() == io::ErrorKind::UnexpectedEof));
}

#[test]
fn invalid_stream_id_never_receives_input_or_frame_credit() {
    for stream in ["str_", "obj_browser", "str_bad-id"] {
        let error = exercise(|mut peer, _send, output| async move {
            let open = peer.opening().await;
            peer.reply(open, json!({"stream": stream})).await;
            assert!(output.recv().await.is_err());
            peer.eof().await;
        }).unwrap_err();
        assert!(matches!(error, TransportError::InvalidReply(_)));
    }
}

#[test]
fn unread_dialog_output_does_not_block_host_close() {
    exercise(|mut peer, _send, output| async move {
        let zero = peer.open_with(Some(true)).await;
        peer.reply(zero, json!({})).await;
        peer.dialog("dlg_waiting", "alert", None).await;
        peer.dialog("dlg_unsupported", "unsupported", None).await;
        let dismissed = peer.answer("dlg_unsupported", false, None).await;
        peer.reply(dismissed, json!({})).await;
        peer.event("surface.notice", BOARD, json!({"stream":STREAM, "kind":"closed"})).await;
        let stop = peer.call("surface.stop").await;
        assert!(matches!(output.recv().await, Ok(Output::ScrollGestures(true))));
        assert!(output.recv().await.is_err());
        peer.reply(stop, json!({"stopped": true})).await;
        peer.eof().await;
    }).unwrap_err();
}
