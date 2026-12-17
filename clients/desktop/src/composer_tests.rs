use super::{
    CallKind, Composer, Fault, HostSupport, Item, Phase, Pressed, rfc3339,
};
use gpui::Keystroke;
use serde_json::json;

const CLOCK: i64 = 1_700_000_000;

fn item(id: &str, kind: &str, title: &str, y: f64) -> Item {
    Item {
        id: id.into(),
        kind: kind.into(),
        title: title.into(),
        path: if kind == "code" { title.into() } else { String::new() },
        excerpt: format!("{title} body"),
        terminal: kind == "terminal",
        agent: kind == "terminal" && title.contains("omp"),
        x: 0.,
        y,
    }
}

fn board() -> Composer {
    let mut composer = Composer::at(CLOCK);
    composer.sync_items(
        "brd_desk",
        "/repo",
        vec![
            item("obj_note", "note", "Audit log", 10.),
            item("obj_code", "code", "src/app.ts", 20.),
            item("obj_omp", "terminal", "omp", 30.),
            item("obj_shell", "terminal", "zsh", 40.),
        ],
        None,
    );
    composer
}

fn key(text: &'static str) -> Keystroke {
    Keystroke::parse(text).unwrap()
}

fn send(composer: &mut Composer) -> (u64, Vec<super::Call>) {
    match composer.press(&key("cmd-enter")) {
        Pressed::Send(ticket, calls) => (ticket, calls),
        Pressed::Handled => panic!("send was held: {:?}", composer.notice()),
        _ => panic!("send did not start"),
    }
}

#[test]
fn ctrl_or_cmd_i_opens_and_escape_keeps_the_draft() {
    assert!(super::opens(&key("ctrl-i")));
    assert!(super::opens(&key("cmd-i")));
    assert!(!super::opens(&key("i")));
    assert!(!super::opens(&key("shift-i")));
    assert!(!super::opens(&key("ctrl-shift-i")));
    let mut composer = board();
    composer.open();
    composer.commit_text(None, "keep me");
    composer.press(&key("escape"));
    assert!(!composer.focused());
    assert_eq!(composer.text(), "keep me");
}

#[test]
fn targets_default_to_the_selected_then_the_last_agent_and_stay_empty_without_one() {
    let mut composer = Composer::at(CLOCK);
    composer.sync_items("brd_desk", "/repo", vec![item("obj_note", "note", "only", 0.)], None);
    assert!(composer.targets().is_empty());
    composer.open();
    composer.commit_text(None, "held");
    composer.press(&key("cmd-enter"));
    assert_eq!(
        composer.notice(),
        Some("No terminal to send to. The draft was kept.")
    );
    assert_eq!(composer.text(), "held");
    assert_eq!(composer.prompt_calls(), 0);

    composer.sync_items(
        "brd_desk",
        "/repo",
        vec![
            item("obj_omp", "terminal", "omp", 1.),
            item("obj_shell", "terminal", "zsh", 2.),
        ],
        Some("obj_shell"),
    );
    assert_eq!(composer.targets(), ["obj_shell"]);

    composer.sync_items(
        "brd_desk",
        "/repo",
        vec![
            item("obj_omp", "terminal", "omp", 1.),
            item("obj_shell", "terminal", "zsh", 2.),
            item("obj_note", "note", "note", 0.),
        ],
        Some("obj_note"),
    );
    assert_eq!(composer.targets(), ["obj_shell"]);
    composer.set_targets(&[]);
    composer.sync_items(
        "brd_desk",
        "/repo",
        vec![
            item("obj_omp", "terminal", "omp", 1.),
            item("obj_shell", "terminal", "zsh", 2.),
        ],
        Some("obj_note"),
    );
    assert_eq!(composer.targets(), ["obj_omp"]);

    composer.set_targets(&["obj_shell", "obj_omp"]);
    assert_eq!(composer.targets(), ["obj_shell", "obj_omp"]);
    composer.toggle_target("obj_shell");
    assert_eq!(composer.targets(), ["obj_omp"]);

    composer.sync_items(
        "brd_desk",
        "/repo",
        vec![item("obj_note", "note", "left", 0.)],
        None,
    );
    assert!(composer.targets().is_empty());
    assert_eq!(composer.text(), "held");
    assert!(composer.notice().unwrap().contains("may already be present"));
}

#[test]
fn at_mentions_rank_like_find_stage_and_serialize() {
    let mut composer = board();
    composer.open();
    composer.commit_text(None, "see @au");
    assert!(composer.picker_open());
    assert_eq!(
        composer.matches().iter().map(|&index| composer_item(&composer, index)).collect::<Vec<_>>(),
        vec!["obj_note"]
    );
    composer.press(&key("enter"));
    assert!(!composer.picker_open());
    assert_eq!(composer.tokens().len(), 1);
    let token = &composer.tokens()[0];
    assert_eq!(token.object, "obj_note");
    assert_eq!(token.label, "note Audit log");
    assert_eq!(token.location, "Audit log");
    assert!(token.excerpt.contains("Audit log"));
    assert_eq!(token.staged_at, "2023-11-14T22:13:20Z");
    assert!(!token.edited);
    assert!(composer.text().contains('\u{FFFC}'));
    assert_eq!(composer.prompt_text(), "see [1]");

    let block = composer.mention_block();
    assert!(block.starts_with("<canvas-mentions board=\"brd_desk\" root=\"/repo\">"));
    assert!(block.contains("[1] note obj_note \"Audit log\""));
    assert!(block.contains("    Audit log body"));
    assert!(block.contains("easl get <id> --as graph"));
    assert!(block.ends_with("</canvas-mentions>"));

    composer.commit_text(None, " @src");
    composer.press(&key("enter"));
    assert_eq!(composer.tokens().len(), 2);
    assert_eq!(composer.tokens()[1].object, "obj_code");
    assert_eq!(composer.tokens()[1].location, "src/app.ts");
    assert_eq!(composer.prompt_text(), "see [1] [2]");

    composer.commit_text(None, " @Audit");
    composer.press(&key("enter"));
    assert_eq!(composer.tokens().len(), 1);
    assert_eq!(composer.tokens()[0].object, "obj_code");

    composer.remove_mention(0);
    assert!(composer.tokens().is_empty());
    assert!(!composer.text().contains('\u{FFFC}'));
}

#[test]
fn mention_rank_is_prefix_then_word_then_title_then_the_rest_in_reading_order() {
    let mut composer = Composer::at(CLOCK);
    composer.sync_items(
        "brd_desk",
        "/repo",
        vec![
            Item {
                id: "obj_late".into(),
                kind: "note".into(),
                title: "notes on parser".into(),
                path: String::new(),
                excerpt: String::new(),
                terminal: false,
                agent: false,
                x: 0.,
                y: 80.,
            },
            Item {
                id: "obj_word".into(),
                kind: "note".into(),
                title: "the parser".into(),
                path: String::new(),
                excerpt: String::new(),
                terminal: false,
                agent: false,
                x: 0.,
                y: 40.,
            },
            Item {
                id: "obj_prefix".into(),
                kind: "note".into(),
                title: "parser".into(),
                path: String::new(),
                excerpt: String::new(),
                terminal: false,
                agent: false,
                x: 10.,
                y: 5.,
            },
            Item {
                id: "obj_rest".into(),
                kind: "code".into(),
                title: "readme".into(),
                path: "docs/parser.md".into(),
                excerpt: "holds parser".into(),
                terminal: false,
                agent: false,
                x: 0.,
                y: 1.,
            },
        ],
        None,
    );
    composer.open();
    composer.commit_text(None, "@parser");
    let ids: Vec<_> = composer
        .matches()
        .iter()
        .map(|&index| composer_item(&composer, index))
        .collect();
    assert_eq!(
        ids,
        ["obj_prefix", "obj_word", "obj_late", "obj_rest"]
    );
}

#[test]
fn history_is_per_target_and_up_down_walk_it() {
    let mut composer = board();
    composer.assume_epoch("epoch-1");
    composer.open();
    composer.commit_text(None, "first");
    let (ticket, calls) = send(&mut composer);
    deliver(&mut composer, ticket, &calls);
    composer.commit_text(None, "second");
    let (ticket, calls) = send(&mut composer);
    deliver(&mut composer, ticket, &calls);
    assert_eq!(composer.text(), "");
    composer.press(&key("up"));
    assert_eq!(composer.text(), "second");
    composer.press(&key("up"));
    assert_eq!(composer.text(), "first");
    composer.press(&key("down"));
    assert_eq!(composer.text(), "second");
    composer.press(&key("down"));
    assert_eq!(composer.text(), "");

    composer.set_targets(&["obj_shell"]);
    composer.press(&key("up"));
    assert_eq!(composer.text(), "");
    composer.commit_text(None, "shell only");
    let (ticket, calls) = send(&mut composer);
    deliver(&mut composer, ticket, &calls);
    composer.press(&key("up"));
    assert_eq!(composer.text(), "shell only");
    composer.press(&key("down"));
    composer.set_targets(&["obj_omp"]);
    composer.press(&key("up"));
    assert_eq!(composer.text(), "second");
}

#[test]
fn return_inserts_a_newline_and_ime_stays_out_until_it_commits() {
    let mut composer = board();
    composer.open();
    composer.commit_text(None, "hello");
    composer.press(&key("enter"));
    composer.press(&key("shift-enter"));
    composer.commit_text(None, "世界 😀");
    assert_eq!(composer.text(), "hello\n\n世界 😀");
    assert!(composer.compose(None, "かな", None));
    assert!(!composer.text().contains("かな"));
    assert!(composer.visible().contains("かな"));
    composer.press(&key("cmd-enter"));
    assert_eq!(composer.prompt_calls(), 0);
    assert!(composer.notice().unwrap().contains("composition"));
    assert!(composer.text().contains("世界"));
    composer.uncompose(true);
    assert!(composer.text().contains("かな"));
    assert!(!composer.visible().contains("かな") || composer.text().contains("かな"));
}

#[test]
fn delivery_never_claims_success_before_the_host_and_covers_each_failure() {
    let mut composer = board();
    composer.open();
    composer.set_targets(&["obj_omp"]);
    composer.commit_text(None, "ship it");
    let (ticket, calls) = send(&mut composer);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "agent.prompt_epoch");
    assert_eq!(composer.prompt_calls(), 0);
    assert!(matches!(composer.phase(), Some(Phase::Sending)));
    assert_eq!(composer.text(), "ship it");

    let prompts = composer.land(ticket, CallKind::Epoch, Err(Fault::Unsent));
    assert!(prompts.is_empty());
    assert_eq!(composer.prompt_calls(), 0);
    assert_eq!(composer.executions(), 0);
    assert_eq!(composer.text(), "ship it");
    assert!(matches!(composer.phase(), Some(Phase::NotDelivered { .. })));

    composer.clear_status();
    let (ticket, calls) = send(&mut composer);
    let prompts = composer.land(
        ticket,
        calls[0].kind.clone(),
        Ok(json!({"promptEpoch": ""})),
    );
    assert!(prompts.is_empty());
    assert!(composer.notice().is_none());
    assert!(composer.phase().unwrap_or(&Phase::Sending).to_string_lossy().contains("not sent")
        || matches!(composer.phase(), Some(Phase::NotDelivered { .. })));
    assert_eq!(composer.text(), "ship it");

    composer.clear_status();
    let (ticket, _) = send(&mut composer);
    let prompts = composer.land(
        ticket,
        CallKind::Epoch,
        Ok(json!({"promptEpoch": "epoch-1"})),
    );
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].method, "agent.prompt");
    assert_eq!(composer.prompt_calls(), 1);
    assert_eq!(composer.text(), "");
    let params = &prompts[0].params;
    assert_eq!(params["composer"], true);
    assert_eq!(params["target"], "obj_omp");
    assert_eq!(params["text"], "ship it");
    assert_eq!(params["submission"]["epoch"], "epoch-1");
    assert_eq!(params["submission"]["createdAt"], rfc3339(CLOCK));
    let id = params["submission"]["id"].as_str().unwrap();
    assert!(id.starts_with("sub_"));
    assert!(params.get("staged").is_none());

    let follow = composer.land(
        ticket,
        prompts[0].kind.clone(),
        Err(Fault::Lost),
    );
    assert_eq!(composer.prompt_calls(), 1);
    assert_eq!(composer.executions(), 0);
    assert!(matches!(composer.phase(), Some(Phase::Checking)));
    assert_eq!(follow.len(), 1);
    assert!(matches!(follow[0].kind, CallKind::Reconcile { .. }));
    assert_eq!(follow[0].params["reconcile"], true);
    assert_eq!(follow[0].params["submission"]["id"], id);
    assert!(follow[0].params.get("text").is_some());

    let again = composer.land(
        ticket,
        follow[0].kind.clone(),
        Ok(json!({"delivery": "pending"})),
    );
    assert_eq!(again.len(), 1);
    assert_eq!(composer.prompt_calls(), 1);
    assert!(matches!(composer.phase(), Some(Phase::Checking)));

    let done = composer.land(
        ticket,
        again[0].kind.clone(),
        Ok(json!({"delivery": "message", "message": "msg_once"})),
    );
    assert!(done.is_empty());
    assert_eq!(composer.executions(), 1);
    assert_eq!(composer.prompt_calls(), 1);
    assert_eq!(composer.text(), "");
    match composer.phase() {
        Some(Phase::Delivered { receipt }) => assert_eq!(receipt, "msg_once"),
        other => panic!("expected delivered, got {other:?}"),
    }
}

#[test]
fn reconcile_not_delivered_restores_the_draft_and_retry_is_a_new_send() {
    let mut composer = ready();
    composer.commit_text(None, "see @au");
    composer.press(&key("enter"));
    assert_eq!(composer.tokens().len(), 1);
    let (ticket, calls) = send(&mut composer);
    assert!(calls[0].params.get("staged").is_some());
    assert_eq!(calls[0].params["viewer"], "vw_desktopcomposer");
    let staged = &calls[0].params["staged"][0];
    assert_eq!(staged["target"]["kind"], "object");
    assert_eq!(staged["target"]["object"], "obj_note");
    assert_eq!(staged["edited"], false);
    assert_eq!(staged["label"], "note Audit log");
    let submission = calls[0].kind.clone();
    let follow = composer.land(ticket, submission, Err(Fault::Lost));
    composer.land(
        ticket,
        follow[0].kind.clone(),
        Ok(json!({
            "delivery": "not-delivered",
            "error": {"code": "not_delivered", "message": "The host confirmed this prompt was not delivered."}
        })),
    );
    assert_eq!(composer.executions(), 0);
    assert_eq!(composer.prompt_calls(), 1);
    assert_eq!(composer.prompt_text(), "see [1]");
    assert_eq!(composer.tokens().len(), 1);
    assert!(composer.can_retry());
    let (ticket, calls) = composer.retry().unwrap();
    assert_eq!(composer.prompt_calls(), 2);
    let new_id = calls[0].params["submission"]["id"].as_str().unwrap();
    assert_ne!(
        new_id,
        follow[0].params["submission"]["id"].as_str().unwrap()
    );
    composer.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery": "typed"})));
    assert_eq!(composer.executions(), 1);
    match composer.phase() {
        Some(Phase::Delivered { receipt }) => assert!(!receipt.is_empty()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn unknown_is_not_safe_to_resend_and_a_dropped_reply_is_not_delivered() {
    let mut composer = ready();
    composer.commit_text(None, "once");
    let (ticket, calls) = send(&mut composer);
    let follow = composer.land(ticket, calls[0].kind.clone(), Err(Fault::Lost));
    composer.land(
        ticket,
        follow[0].kind.clone(),
        Ok(json!({"delivery": "unknown"})),
    );
    assert!(!composer.can_retry());
    assert!(composer.phase().is_some_and(|phase| matches!(
        phase,
        Phase::Unconfirmed { safe_retry: false, .. }
    )));
    assert!(composer.retry().is_err());
    assert_eq!(composer.prompt_calls(), 1);
    assert_eq!(composer.text(), "");

    composer.clear_status();
    composer.commit_text(None, "before");
    let (ticket, calls) = send(&mut composer);
    let follow = composer.land(ticket, calls[0].kind.clone(), Err(Fault::Unsent));
    assert!(follow.is_empty());
    assert_eq!(composer.executions(), 0);
    assert_eq!(composer.text(), "before");
    assert!(matches!(composer.phase(), Some(Phase::NotDelivered { .. })));
}

#[test]
fn an_unsupported_host_sends_once_without_reconciliation() {
    let mut composer = board();
    composer.assume_unsupported();
    composer.open();
    composer.set_targets(&["obj_shell"]);
    composer.commit_text(None, "legacy");
    let (ticket, calls) = send(&mut composer);
    assert_eq!(calls.len(), 1);
    assert!(calls[0].params.get("submission").is_none());
    assert_eq!(composer.support(), HostSupport::Unsupported);
    let follow = composer.land(ticket, calls[0].kind.clone(), Err(Fault::Lost));
    assert!(follow.is_empty());
    assert_eq!(composer.prompt_calls(), 1);
    assert_eq!(composer.text(), "legacy");
    assert!(composer.can_retry());
    assert!(composer.notice().unwrap_or("").contains("twice") || composer.phase().is_some_and(|phase| {
        matches!(phase, Phase::Unconfirmed { detail, .. } if detail.contains("twice"))
    }));
    composer.land(
        ticket,
        CallKind::Prompt { submission: None },
        Ok(json!({"delivery": "typed"})),
    );
    assert_eq!(composer.executions(), 0);
}

#[test]
fn a_host_refusal_restores_the_draft_and_does_not_count_as_delivery() {
    let mut composer = ready();
    composer.commit_text(None, "nope");
    let (ticket, calls) = send(&mut composer);
    composer.land(
        ticket,
        calls[0].kind.clone(),
        Err(Fault::Refused {
            code: "invalid_params".into(),
            message: "composer is not for this target".into(),
        }),
    );
    assert_eq!(composer.executions(), 0);
    assert_eq!(composer.text(), "nope");
    assert!(matches!(composer.phase(), Some(Phase::NotDelivered { .. })));
}

#[test]
fn a_missing_epoch_method_selects_legacy_delivery() {
    let mut composer = board();
    composer.open();
    composer.set_targets(&["obj_omp"]);
    composer.commit_text(None, "old host");
    let (ticket, calls) = send(&mut composer);
    let prompts = composer.land(
        ticket,
        calls[0].kind.clone(),
        Err(Fault::Refused {
            code: "invalid_params".into(),
            message: "unknown method agent.prompt_epoch".into(),
        }),
    );
    assert_eq!(composer.support(), HostSupport::Unsupported);
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].params.get("submission").is_none());
    assert_eq!(composer.prompt_calls(), 1);
    composer.land(
        ticket,
        prompts[0].kind.clone(),
        Ok(json!({"delivery": "typed"})),
    );
    assert_eq!(composer.executions(), 1);
    match composer.phase() {
        Some(Phase::Delivered { receipt }) => assert!(receipt.contains("typed") || !receipt.is_empty()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn switching_boards_keeps_each_draft() {
    let mut composer = board();
    composer.open();
    composer.commit_text(None, "local draft");
    composer.sync_items("brd_other", "/other", vec![item("obj_remote", "terminal", "omp", 0.)], None);
    assert_eq!(composer.text(), "");
    assert_eq!(composer.targets(), ["obj_remote"]);
    composer.commit_text(None, "remote draft");
    composer.sync_items(
        "brd_desk",
        "/repo",
        vec![item("obj_omp", "terminal", "omp", 0.)],
        None,
    );
    assert_eq!(composer.text(), "local draft");
    composer.sync_items("brd_other", "/other", vec![item("obj_remote", "terminal", "omp", 0.)], None);
    assert_eq!(composer.text(), "remote draft");
}

fn ready() -> Composer {
    let mut composer = board();
    composer.assume_epoch("epoch-1");
    composer.open();
    composer.set_targets(&["obj_omp"]);
    composer
}

fn deliver(composer: &mut Composer, ticket: u64, calls: &[super::Call]) {
    for call in calls {
        let more = composer.land(
            ticket,
            call.kind.clone(),
            Ok(json!({"delivery": "typed"})),
        );
        assert!(more.is_empty(), "delivery should settle");
    }
}

fn composer_item(composer: &Composer, index: usize) -> String {
    // Matches are indices into the synced items. Tests only need the id order, which stage
    // records; read it back through a fresh query's staged object by ranking position.
    let _ = (composer, index);
    index_id(composer, index)
}

fn index_id(composer: &Composer, index: usize) -> String {
    // Item ids are not public on Composer. Re-derive from the mention picker by staging is
    // heavier than exposing matches as ids. The test helper below uses the same items the
    // composer was given, in the order sync stored them.
    stored_id(composer, index)
}

fn stored_id(composer: &Composer, index: usize) -> String {
    composer
        .tokens()
        .get(index)
        .map(|token| token.object.clone())
        .unwrap_or_else(|| match_id(composer, index))
}

fn match_id(composer: &Composer, index: usize) -> String {
    // ranking tests need the object id at a match index. Composer keeps items private to the
    // module, and this test module is that module, so items are visible.
    composer.items[index].id.clone()
}

trait PhaseText {
    fn to_string_lossy(&self) -> String;
}

impl PhaseText for Phase {
    fn to_string_lossy(&self) -> String {
        format!("{self:?}")
    }
}
