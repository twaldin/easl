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
