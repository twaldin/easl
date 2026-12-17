use super::*;
use gpui::DevicePixels;
use image::{
    ExtendedColorType, ImageEncoder,
    codecs::{jpeg::JpegEncoder, png::PngEncoder},
};
use smol::{Timer, net::unix::UnixStream};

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
        self.ack(0).await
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
                    serve(
                        client,
                        BOARD,
                        TILE,
                        1.5,
                        &mut inputs,
                        &pictures,
                        Duration::from_secs(1),
                    ),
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
    send.try_send(Input::Answer(Answer { dialog: id.into(), accept, text: text.map(str::to_owned) }))
        .unwrap();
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

#[test]
fn direct_frame_waits_for_paint_and_input_is_batched_in_order() {
    exercise(|mut peer, send, pictures| async move {
        let zero = peer.open(&pictures).await;
        peer.frame(jpeg(1)).await;
        let picture = picture(&pictures).await;
        assert_eq!(picture.size, [80.0, 40.0]);
        let pixel = &picture.image.as_bytes(0).unwrap()[..4];
        assert!(pixel[0] < 50 && pixel[2] > 180);
        send.try_send(Input::Event(json!({"seq": 900, "kind": "text", "text": "1"})))
            .unwrap();
        let first = input(&mut peer, 1, 1).await;
        peer.reply(zero, json!({})).await;
        picture.painted.send(true).await.unwrap();
        let ack = peer.ack(1).await;
        for seq in 2..=130 {
            send.try_send(Input::Event(json!({"kind": "text", "text": seq.to_string()})))
                .unwrap();
        }
        peer.reply(first, json!({"accepted": 1})).await;
        peer.reply(ack, json!({})).await;
        let full = input(&mut peer, 2, 128).await;
        peer.reply(full, json!({"accepted": 128})).await;
        let last = input(&mut peer, 130, 1).await;
        send.try_send(Input::Event(json!({"kind": "text", "text": "never send"})))
            .unwrap();
        send.close();
        peer.reply(last, json!({"accepted": 1})).await;
        peer.stop().await;
    })
    .unwrap();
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
        read.try_send("viewer clipboard\nsecond line".to_owned()).unwrap();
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

#[test]
fn closing_with_a_full_batch_stops_even_without_the_outstanding_input_reply() {
    exercise(|mut peer, send, pictures| async move {
        let zero = peer.open(&pictures).await;
        peer.reply(zero, json!({})).await;
        send.try_send(Input::Event(json!({"kind":"text", "text":"1"}))).unwrap();
        let _unanswered = input(&mut peer, 1, 1).await;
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
                ("brd_other", STREAM, json!(14)),
                (BOARD, "str_stale", json!(15)),
                (BOARD, "", json!(16)),
                (BOARD, STREAM, json!(0)),
                (BOARD, STREAM, json!(MAX_INTEGER + 1)),
                (BOARD, STREAM, json!(1.5)),
                (BOARD, STREAM, json!(17)),
                (BOARD, STREAM, json!(MAX_INTEGER)),
            ] {
                peer.event("surface.scrollUnhandled", board, json!({"stream": stream, "gesture": gesture})).await;
            }
            peer.reply(call, json!({"accepted": 1})).await;
            peer.dialog("dlg_next", "alert", None).await;
            if capable {
                assert!(matches!(output.recv().await, Ok(Output::ScrollUnhandled(17))));
                assert!(matches!(output.recv().await, Ok(Output::ScrollUnhandled(MAX_INTEGER))));
            }
            shown_dialog(&output, "dlg_next", DialogKind::Alert).await;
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
        send.try_send(Input::Event(json!({"kind":"text", "text":"1"}))).unwrap();
        let blocked = input(&mut peer, 1, 1).await;
        for seq in 2..=129 {
            send.try_send(Input::Event(json!({"kind":"text", "text":seq.to_string()}))).unwrap();
        }
        while !send.is_empty() {
            future::yield_now().await;
        }
        peer.dialog("dlg_alert", "alert", None).await;
        shown_dialog(&output, "dlg_alert", DialogKind::Alert).await;
        send.try_send(Input::Event(json!({"kind":"text", "text":"130"}))).unwrap();
        answer(&send, "dlg_stale", true, None);
        answer(&send, "dlg_alert", true, None);
        let reply = peer.answer("dlg_alert", true, None).await;
        peer.reply(reply, json!({})).await;
        peer.reply(blocked, json!({"accepted": 1})).await;
        let full = input(&mut peer, 2, 128).await;
        peer.reply(full, json!({"accepted": 128})).await;
        let last = input(&mut peer, 130, 1).await;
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
        let zero = peer.ack(0).await;
        peer.reply(zero, json!({})).await;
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

        for kind in ["login", "select", "file", "unknown"] {
            peer.dialog(kind, kind, None).await;
            let dismissed = peer.answer(kind, false, None).await;
            peer.reply(dismissed, json!({})).await;
        }
        peer.frame(png(1)).await;
        picture(&output).await.painted.send(true).await.unwrap();
        let ack = peer.ack(1).await;
        peer.reply(ack, json!({})).await;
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
        peer.dialog("dlg_unsupported", "login", None).await;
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
