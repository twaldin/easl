use super::{
    CallKind, Composer, Fault, Item, Phase, Pressed, rfc3339,
};
use crate::answering::{NOTE_BYTES, Pasted};
use gpui::Keystroke;
use serde_json::json;

const CLOCK: i64 = 1_700_000_000;
const WORD_SELECT_RIGHT: &str = if cfg!(target_os = "macos") {
    "alt-shift-right"
} else {
    "ctrl-shift-right"
};

fn item(id: &str, kind: &str, title: &str, y: f64) -> Item {
    Item {
        id: id.into(),
        kind: kind.into(),
        title: title.into(),
        path: if kind == "code" { title.into() } else { String::new() },
        excerpt: format!("{title} body"),
        terminal: kind == "terminal",
        agent: kind == "terminal" && title.contains("omp"),
        takes_mentions: kind == "terminal",
        managed_omp: false,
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

fn mention_scene(markdown: &str) -> super::Scene {
    let object = |id: &str, x, y, w, z, title: &str, markdown: &str| json!({
        "id": id, "type": "note", "rev": 1, "z": z,
        "frame": { "x": x, "y": y, "w": w, "h": 120 },
        "props": { "title": title, "markdown": markdown }
    });
    let snapshot = json!({
        "board": "brd_desk", "root": "/repo", "revision": 1,
        "objects": [
            object("obj_right", 120, 10, 120, 1, "Right", ""),
            object("obj_left", 0, 10, 120, 2, "Left", ""),
            object("obj_note", 120, 0, 120, 3, "Audit log", markdown),
            object("obj_undrawn", 0, 0, 0, 4, "Undrawn", ""),
            object("obj_extra", 120, 20, 120, 5, "Extra", ""),
        ]
    });
    super::Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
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

fn send_ready(composer: &mut Composer) -> (u64, Vec<super::Call>) {
    let (ticket, calls) = send(composer);
    assert_eq!(calls[0].kind, CallKind::Epoch);
    let calls = composer.land(
        ticket,
        CallKind::Epoch,
        Ok(json!({"promptEpoch": "epoch-1"})),
    );
    (ticket, calls)
}

#[test]
fn escape_keeps_the_draft() {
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
    composer.toggle_target("obj_shell");
    composer.sync_items(
        "brd_desk",
        "/repo",
        vec![
            item("obj_omp", "terminal", "omp", 1.),
            item("obj_shell", "terminal", "zsh", 2.),
        ],
        Some("obj_note"),
    );
    assert!(composer.targets().is_empty());
    assert!(composer.begin().is_err());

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

fn mention_terminals(ids: &[&str]) -> super::Scene {
    let objects: Vec<_> = ids.iter().enumerate().map(|(z, id)| json!({
        "id": id, "type": "terminal", "rev": 1, "z": z,
        "frame": { "x": z * 120, "y": 0, "w": 100, "h": 100 }, "props": {}
    })).collect();
    let snapshot = json!({
        "board": "brd_desk", "root": "/repo", "revision": 1, "objects": objects,
    });
    super::Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
}

#[test]
fn paste_mentions_prefers_typing_then_first_dock_target_then_selection_then_fallback() {
    let scene = mention_terminals(&["obj_typing", "obj_shell", "obj_omp", "obj_selected"]);
    let mut composer = board();
    composer.set_targets(&["obj_shell", "obj_omp"]);
    let selected = Some("obj_selected");
    assert_eq!(composer.mention_target(&scene, Some("obj_typing"), selected), Some("obj_typing"));
    assert_eq!(composer.mention_target(&scene, Some("obj_gone"), selected), Some("obj_shell"));

    let mut implicit = board();
    assert_eq!(implicit.mention_target(&scene, None, selected), Some("obj_omp"));
    let without_default = mention_terminals(&["obj_typing", "obj_selected"]);
    assert_eq!(implicit.mention_target(&without_default, None, selected), selected);
    implicit.last_terminal = Some("obj_typing".into());
    assert_eq!(implicit.mention_target(&without_default, None, Some("obj_gone")), Some("obj_typing"));
}

#[test]
fn paste_mentions_does_not_fall_back_from_an_empty_or_stale_explicit_dock_target() {
    let scene = mention_terminals(&["obj_omp", "obj_selected"]);
    let mut composer = board();
    let selected = Some("obj_selected");
    composer.set_targets(&["obj_shell", "obj_omp"]);
    assert_eq!(composer.mention_target(&scene, None, selected), Some("obj_shell"));
    composer.set_targets(&[]);
    assert_eq!(composer.mention_target(&scene, None, selected), None);
    assert_eq!(composer.mention_target(&scene, selected, selected), selected);
}

#[test]
fn a_prompt_goes_to_the_agent_that_had_the_keys_last() {
    let mut composer = Composer::at(CLOCK);
    let terminal = |id: &str, agent| Item { agent, ..item(id, "terminal", id, 0.) };
    let items = || vec![terminal("obj_a", true), terminal("obj_b", true), terminal("obj_shell", false)];
    let open = |composer: &mut Composer| {
        composer.open();
        composer.sync_items("brd_desk", "/repo", items(), None);
        let target = composer.targets().to_vec();
        composer.close();
        target
    };
    assert_eq!(open(&mut composer), ["obj_a"], "the first agent, until one is used");
    let mut composer = Composer::at(CLOCK);
    composer.sync_items("brd_desk", "/repo", items(), None);
    composer.terminal_focused("obj_b", true);
    assert!(!composer.in_use(), "a bar that nobody opened stays out of the way");
    composer.terminal_focused("obj_shell", false);
    assert_eq!(open(&mut composer), ["obj_b"], "a shell takes no prompts from an agent");
    composer.terminal_focused("obj_a", true);
    assert_eq!(open(&mut composer), ["obj_a"]);

    composer.open();
    composer.commit_text(None, "for b");
    composer.set_targets(&["obj_b"]);
    composer.close();
    composer.terminal_focused("obj_a", true);
    assert_eq!(open(&mut composer), ["obj_b"], "a draft keeps the target picked for it");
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
    assert_eq!(token.wire(&token.id), json!({
        "id": token.id, "target": {"kind": "object", "object": "obj_note"}, "label": "note Audit log",
        "stagedAt": "2023-11-14T22:13:20Z", "edited": false,
    }));
    assert_eq!((token.mention.name.as_str(), token.mention.detail.as_str()), ("note Audit log", ""));
    assert_eq!(token.staged_at, "2023-11-14T22:13:20Z");
    assert!(!token.edited);
    assert!(composer.text().contains('\u{FFFC}'));
    assert_eq!(composer.prompt_text(), "see [1]");

    composer.commit_text(None, " @src");
    composer.press(&key("enter"));
    assert_eq!(composer.tokens().len(), 2);
    assert_eq!(composer.tokens()[1].mention.tile(), "obj_code");
    assert!(composer.tokens()[1].mention.detail.starts_with("src/app.ts"));
    assert_eq!(composer.prompt_text(), "see [1] [2]");

    composer.commit_text(None, " @Audit");
    composer.press(&key("enter"));
    assert_eq!(composer.tokens().len(), 1);
    assert_eq!(composer.tokens()[0].mention.tile(), "obj_code");

    composer.remove_mention(0);
    assert!(composer.tokens().is_empty());
    assert!(!composer.text().contains('\u{FFFC}'));
}

fn stage(composer: &mut Composer, ids: &[&str]) {
    let scene = mention_scene("preview");
    for id in ids {
        assert_eq!(composer.toggle_mention(super::whole(scene.object(id).unwrap())), Ok(true));
    }
}

#[test]
fn a_mention_goes_in_at_the_caret_and_out_again_and_leaves_the_draft_as_it_was() {
    let mut c = board();
    c.open();
    c.commit_text(None, "Keep this text  ");
    c.press(&key("ctrl-a"));
    stage(&mut c, &["obj_note", "obj_left"]);
    assert_eq!(c.prompt_text(), "Keep this text  [1][2]");
    let left = super::whole(mention_scene("edited").object("obj_left").unwrap());
    assert_eq!(c.toggle_mention(left), Ok(false), "it was there already");
    let line = super::Mention { target: json!({"kind": "code", "object": "obj_note"}), ..c.tokens()[0].mention.clone() };
    assert_eq!(c.toggle_mention(line), Ok(true), "a thing in a tile is another than the tile");
    let objects: Vec<_> = c.tokens().iter().map(|chip| (chip.mention.tile(), chip.mention.target["kind"].as_str().unwrap())).collect();
    assert_eq!(objects, [("obj_note", "object"), ("obj_note", "code")]);
    assert!(c.clear_mentions());
    assert_eq!(c.text(), "Keep this text  ");
}

/// A bar with the keys, whose prompts go to `targets`.
fn sending_to(targets: &[&str]) -> Composer {
    let mut c = board();
    c.open();
    c.set_targets(targets);
    c
}

#[test]
fn the_list_steps_to_its_ends_and_adds_a_terminal_without_closing() {
    let mut c = sending_to(&["obj_omp"]);
    c.list_targets(None);
    assert_eq!(c.previewed(), Some("obj_shell"), "the first one that is no target yet");
    c.press(&key("down"));
    assert_eq!(c.previewed(), Some("obj_shell"));
    c.press(&key("enter"));
    assert_eq!(c.targets(), ["obj_omp", "obj_shell"]);
    c.press(&key("up"));
    c.press(&key("up"));
    assert_eq!(c.previewed(), Some("obj_omp"));
    c.press(&key("enter"));
    assert_eq!(c.targets(), ["obj_shell"]);
}

#[test]
fn the_last_target_stays() {
    let mut c = sending_to(&["obj_omp"]);
    c.list_targets(None);
    c.pick_target("obj_omp");
    assert_eq!(c.targets(), ["obj_omp"]);
}

#[test]
fn a_target_is_replaced_in_its_place_and_never_twice() {
    let mut c = sending_to(&["obj_omp"]);
    c.list_targets(Some("obj_omp"));
    c.press(&key("down"));
    c.press(&key("enter"));
    assert_eq!(c.targets(), ["obj_shell"]);
    assert_eq!(c.previewed(), None, "the list closes");

    let mut c = sending_to(&["obj_omp", "obj_shell"]);
    c.list_targets(Some("obj_omp"));
    c.pick_target("obj_shell");
    assert_eq!(c.targets(), ["obj_shell"]);
}

#[test]
fn the_list_highlights_another_terminal_when_the_highlighted_one_goes() {
    let mut c = sending_to(&["obj_omp"]);
    c.list_targets(None);
    assert_eq!(c.previewed(), Some("obj_shell"));
    c.sync_items("brd_desk", "/repo", vec![item("obj_omp", "terminal", "omp", 30.), item("obj_new", "terminal", "new", 40.)], None);
    assert_eq!(c.previewed(), Some("obj_omp"));
    c.press(&key("down"));
    c.press(&key("enter"));
    assert_eq!(c.targets(), ["obj_omp", "obj_new"]);
}

#[test]
fn the_list_closes_on_escape_or_another_key_and_the_bar_keeps_the_keys() {
    let mut c = sending_to(&["obj_omp"]);
    c.list_targets(None);
    assert!(matches!(c.press(&key("escape")), Pressed::Handled));
    assert!(c.focused() && c.previewed().is_none());
    c.list_targets(None);
    c.press(&key("left"));
    assert!(c.focused() && c.previewed().is_none());
    c.list_targets(None);
    c.list_targets(None);
    assert_eq!(c.previewed(), None, "the same click again closes it");
}

#[test]
fn remove_last_mention_uses_staging_order_rather_than_position_in_the_draft() {
    let mut c = ready();
    c.commit_text(None, "keep @au");
    c.press(&key("enter"));
    c.commit_text(Some(0..0), "@src");
    c.press(&key("enter"));
    assert_eq!(c.tokens()[0].mention.tile(), "obj_code");
    assert!(c.remove_last_mention());
    assert_eq!(c.prompt_text(), "keep [1]");
    assert_eq!(c.tokens()[0].mention.tile(), "obj_note");
}

#[test]
fn terminal_paste_consumes_only_the_delivered_chips_on_their_own_board() {
    let mut c = ready();
    c.commit_text(None, "draft @au");
    c.press(&key("enter"));
    let (_permit, receipt) = c.track_mention_paste("obj_shell");
    let mut received = std::pin::pin!(receipt.received());
    c.refuse_mention_paste_to("obj_omp");
    assert_eq!(smol::block_on(smol::future::poll_once(received.as_mut())), None);
    assert!(c.ready_to_send().is_err());
    c.refuse_mention_paste_to("obj_shell");
    let refused = smol::block_on(received);
    assert_eq!(refused, Err(super::MENTION_PASTE_NOT_READY));
    assert_eq!(c.land_mention_paste(refused), Some(super::MENTION_PASTE_NOT_READY));
    assert_eq!(c.prompt_text(), "draft [1]");
    assert!(c.ready_to_send().is_ok());
    assert!(c.banner().is_none());

    c.track_mention_paste("obj_shell");
    c.commit_text(None, " @src");
    c.press(&key("enter"));
    c.switch_scope("brd_other", "/repo", None);
    c.commit_text(None, "other board");
    c.land_mention_paste(Ok(()));
    assert_eq!(c.text(), "other board");

    c.switch_scope("brd_desk", "/repo", None);
    assert_eq!(c.prompt_text(), "draft  [1]");
    assert_eq!(c.tokens()[0].mention.tile(), "obj_code");
}

#[test]
fn confirmed_terminal_paste_does_not_keep_the_chip_after_clipboard_rollback() {
    let mut c = ready();
    c.commit_text(None, "draft @au");
    c.press(&key("enter"));
    c.track_mention_paste("obj_shell");
    c.press(&key("ctrl-a"));
    let Pressed::Paste(request) = c.press(&key("ctrl-v")) else { panic!("expected a paste") };
    c.land_mention_paste(Ok(()));
    c.paste_landed(request, None);
    assert_eq!(c.text(), "draft ");
    assert!(c.tokens().is_empty());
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
                takes_mentions: false,
                managed_omp: false,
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
                takes_mentions: false,
                managed_omp: false,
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
                takes_mentions: false,
                managed_omp: false,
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
                takes_mentions: false,
                managed_omp: false,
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
    composer.open();
    composer.commit_text(None, "first");
    let (ticket, calls) = send_ready(&mut composer);
    deliver(&mut composer, ticket, &calls);
    composer.commit_text(None, "second");
    let (ticket, calls) = send_ready(&mut composer);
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
    let (ticket, calls) = send_ready(&mut composer);
    deliver(&mut composer, ticket, &calls);
    composer.press(&key("up"));
    assert_eq!(composer.text(), "shell only");
    composer.press(&key("down"));
    composer.set_targets(&["obj_omp"]);
    composer.press(&key("up"));
    assert_eq!(composer.text(), "second");
}

#[cfg(unix)]
fn persistent_prompt(dir: &std::path::Path, link: &easl_desktop::Link, stored: bool) -> Composer {
    use super::composer_disk::{Archive, Disk};

    let mut c = Composer::at(CLOCK);
    c.disk = Disk::new(Some(dir));
    c.switch_scope("brd_desk", "/repo", Some(link));
    if stored {
        let archive = Archive::read(&c.disk.file(&c.board).unwrap()).unwrap();
        let baseline = archive.baseline().unwrap();
        c.restore_archive(c.board.clone(), archive, baseline);
    }
    c.install_items(board().items.clone(), None);
    c.open();
    c
}

#[cfg(unix)]
#[test]
fn drafts_and_sent_mentions_survive_quit_without_overwriting_another_window() {
    use easl_desktop::Link;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let link = Link::Socket(dir.path().join("daemon.sock"));
    let open = |stored| persistent_prompt(dir.path(), &link, stored);

    let mut first = open(false);
    first.commit_text(None, "Sent prompt for @au");
    first.press(&key("enter"));
    let (ticket, calls) = send_ready(&mut first);
    deliver(&mut first, ticket, &calls);
    first.commit_text(None, "Unsent prompt for @app");
    first.press(&key("enter"));
    let path = first.disk.file(&first.board).unwrap();
    smol::block_on(first.save_archives());
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);

    let mut unchanged = open(true);
    let mut other = open(true);
    assert!(other.text().starts_with("Unsent prompt"));
    assert_eq!(other.tokens()[0].mention.tile(), "obj_code");
    other.commit_text(None, " — revised");
    smol::block_on(other.save_archives());
    smol::block_on(unchanged.save_archives());

    let mut restored = open(true);
    assert!(restored.text().ends_with(" — revised"));
    assert_eq!(restored.tokens()[0].mention.tile(), "obj_code");
    let (ticket, calls) = send_ready(&mut restored);
    assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_code");
    deliver(&mut restored, ticket, &calls);
    restored.press(&key("up"));
    restored.press(&key("up"));
    assert!(restored.text().starts_with("Sent prompt"));
    assert_eq!(restored.tokens()[0].mention.tile(), "obj_note");
    restored.switch_scope("brd_other", "/other", Some(&link));
    restored.press(&key("up"));
    assert!(restored.text().is_empty() && restored.tokens().is_empty());
}

#[cfg(unix)]
#[test]
fn competing_windows_keep_the_other_draft_as_the_newest_history_entry() {
    use easl_desktop::Link;

    for stored in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let link = Link::Socket(dir.path().join("daemon.sock"));
        let open = |stored| persistent_prompt(dir.path(), &link, stored);
        if stored {
            let mut initial = open(false);
            initial.commit_text(None, "Shared draft");
            smol::block_on(initial.save_archives());
        }
        let mut first = open(stored);
        let mut last = open(stored);
        let clear = |c: &mut Composer| {
            c.press(&key("ctrl-a"));
            c.press(&key("backspace"));
        };

        clear(&mut first);
        first.commit_text(None, "First draft for @au");
        first.press(&key("enter"));
        clear(&mut last);
        last.commit_text(None, "Already sent");
        let (ticket, calls) = send_ready(&mut last);
        deliver(&mut last, ticket, &calls);
        last.commit_text(None, "Last draft for @app");
        last.press(&key("enter"));

        smol::block_on(first.save_archives());
        smol::block_on(last.save_archives());

        let mut restored = open(true);
        assert!(restored.text().starts_with("Last draft"));
        assert_eq!(restored.tokens()[0].mention.tile(), "obj_code");
        clear(&mut restored);
        restored.press(&key("up"));
        assert!(restored.text().starts_with("First draft"));
        assert_eq!(restored.tokens()[0].mention.tile(), "obj_note");
        restored.press(&key("up"));
        assert_eq!(restored.text(), "Already sent");
        assert!(restored.tokens().is_empty());
    }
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
fn a_terminal_that_takes_no_mentions_gets_them_as_text_and_its_receipt_is_asked_for_that_text() {
    let mut composer = Composer::at(CLOCK);
    let shell = Item { takes_mentions: false, ..item("obj_shell", "terminal", "zsh", 40.) };
    let items = vec![item("obj_note", "note", "Audit log", 10.), item("obj_omp", "terminal", "omp", 30.), shell];
    composer.sync_items("brd_desk", "/repo", items, None);
    composer.open();
    composer.commit_text(None, "see @au");
    composer.press(&key("enter"));
    composer.set_targets(&["obj_omp", "obj_shell"]);
    let (ticket, mut calls) = send_ready(&mut composer);
    let [beside, within] = &mut calls[..] else { panic!("one call for each target") };
    assert_eq!(beside.params["staged"][0]["target"]["object"], "obj_note");
    assert!(beside.written.is_empty());
    // The host refuses a prompt with mentions that nothing there would take.
    assert!(within.params.get("staged").is_none());
    assert_eq!(within.written[0].mention.tile(), "obj_note");
    let typed = within.params["text"].as_str().unwrap().to_owned();
    composer.write_mentions(within, "<canvas-mentions>\n".into());
    assert_eq!(within.params["text"], format!("<canvas-mentions>\n{typed}"));
    let again = composer.land(ticket, within.kind.clone(), Err(Fault::Lost));
    assert_eq!(again[0].params["text"], within.params["text"], "another text would be another prompt");
}

fn owner_scene(props: serde_json::Value) -> super::Scene {
    let snapshot = json!({"board": "brd_desk", "root": "/repo", "revision": 1, "objects": [
        {"id": "obj_note", "type": "note", "rev": 1, "z": 0,
         "frame": {"x": 0, "y": 0, "w": 120, "h": 80}, "props": {"title": "Audit log"}},
        {"id": "obj_owner", "type": "terminal", "rev": 1, "z": 1,
         "frame": {"x": 0, "y": 100, "w": 120, "h": 80},
         "props": props},
        {"id": "obj_other", "type": "terminal", "rev": 1, "z": 1,
         "frame": {"x": 130, "y": 100, "w": 120, "h": 80}, "props": {"command": ["bash"]}},
    ]});
    super::Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
}

fn managed_owner(terminal_input: Option<bool>) -> super::Scene {
    let mut agent = json!({"kind": "omp-managed"});
    if let Some(enabled) = terminal_input {
        agent["terminalInput"] = json!(enabled);
    }
    owner_scene(json!({"agent":agent, "lifecycle":{"state":"idle"}}))
}

fn owner_composer(scene: &super::Scene) -> Composer {
    let mut composer = Composer::at(CLOCK);
    composer.open();
    composer.sync_scene(scene, Some("obj_owner"), None);
    composer
}

#[test]
fn managed_omp_only_drains_opted_in_prose() {
    for terminal_input in [None, Some(false), Some(true)] {
        let mut composer = owner_composer(&managed_owner(terminal_input));
        composer.commit_text(None, "@au");
        composer.press(&key("enter"));
        composer.commit_text(None, " /api/v1/users returns 500");
        let (_, calls) = send_ready(&mut composer);
        let [call] = &calls[..] else { panic!("one prompt for the owner") };
        assert_eq!(call.params["text"], "[1] /api/v1/users returns 500");
        if terminal_input == Some(true) {
            assert!(call.written.is_empty());
            assert_eq!(call.params["staged"][0]["target"]["object"], "obj_note");
        } else {
            assert!(call.params.get("staged").is_none());
            assert_eq!(call.written[0].mention.tile(), "obj_note");
        }
    }
}

#[test]
fn managed_commands_keep_the_draft_until_mentions_are_removed_then_send_raw_text() {
    let inactive = |mode| owner_scene(json!({"command":["/bin/tstack-v2","owner",mode,"easl"]}));
    for scene in [managed_owner(Some(false)), managed_owner(Some(true)), inactive("attach"), inactive("terminal")] {
        for command in ["/Home", "/Home Wi-Fi", "!ls", "$ ls"] {
            let mut composer = owner_composer(&scene);
            composer.commit_text(None, &format!("{command} @au"));
            composer.press(&key("enter"));
            let draft = composer.text().to_owned();
            assert!(matches!(composer.press(&key("cmd-enter")), Pressed::Handled));
            assert!(composer.notice().unwrap().contains("Remove the mentions to send"));
            assert_eq!(composer.text(), draft);
            assert_eq!(composer.tokens()[0].mention.tile(), "obj_note");

            composer.remove_mention(0);
            let (_, calls) = send_ready(&mut composer);
            let [call] = &calls[..] else { panic!("one prompt for the owner") };
            assert_eq!(call.params["text"], command);
            assert!(call.params.get("staged").is_none() && call.written.is_empty());
        }
    }
}

#[test]
fn a_closed_draft_cannot_send_or_retry_a_command_after_its_terminal_becomes_managed() {
    let before = owner_scene(json!({"command":["bash"]}));
    let after = managed_owner(Some(true));
    for previously_refused in [false, true] {
        let mut composer = owner_composer(&before);
        composer.commit_text(None, "/model @au");
        composer.press(&key("enter"));
        let draft = composer.text().to_owned();
        if previously_refused {
            let (ticket, calls) = send_ready(&mut composer);
            composer.land(ticket, calls[0].kind.clone(), Err(Fault::Unsent));
            assert!(composer.can_retry());
        }
        composer.close();
        composer.sync_scene(&after, Some("obj_owner"), None);
        assert!(if previously_refused { composer.retry() } else { composer.begin() }.is_err());
        assert_eq!(composer.text(), draft);
        assert!(!composer.can_retry());
    }
}

#[test]
fn a_parked_receipt_does_not_resurrect_a_command_retry_for_a_managed_target() {
    let before = owner_scene(json!({"command":["bash"]}));
    let after = managed_owner(Some(true));
    let mut composer = owner_composer(&before);
    composer.set_targets(&["obj_owner", "obj_other"]);
    composer.commit_text(None, "/model @au");
    composer.press(&key("enter"));
    let (ticket, calls) = send_ready(&mut composer);
    composer.land(ticket, calls[0].kind.clone(), Err(Fault::Unsent));
    composer.land(ticket, calls[1].kind.clone(), Err(Fault::Lost));
    let original = host("mixed");
    composer.park(ticket, original.clone(), 1);
    assert!(composer.can_retry());

    composer.clear_status();
    composer.close();
    composer.sync_scene(&after, Some("obj_owner"), None);
    assert!(composer.retry().is_err());
    let banner = composer.banner().unwrap();
    assert!(banner.contains("Remove the mentions to send") && banner.contains("Delivery unknown for other targets"));
    assert!(!composer.can_retry());

    let (ticket, checks) = composer.take_resume(&original, 2).unwrap();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].params["target"], "obj_other");
    composer.land(ticket, checks[0].kind.clone(), Ok(json!({"delivery":"message", "message":"msg_once"})));
    assert!(!composer.can_retry());
    assert_eq!(composer.tokens()[0].mention.tile(), "obj_note");
}

#[test]
fn retry_keeps_other_refused_targets_when_one_becomes_managed() {
    for before_epoch in [false, true] {
        let before = owner_scene(json!({"command":["bash"]}));
        let after = managed_owner(Some(true));
        let mut composer = owner_composer(&before);
        composer.set_targets(&["obj_owner", "obj_other"]);
        composer.commit_text(None, "/model @au");
        composer.press(&key("enter"));
        let (ticket, calls) = send_ready(&mut composer);
        for call in calls {
            composer.land(ticket, call.kind, Err(Fault::Unsent));
        }
        composer.close();
        if !before_epoch {
            composer.sync_scene(&after, Some("obj_owner"), None);
        }
        let (ticket, _) = composer.retry().unwrap();
        if before_epoch {
            composer.sync_scene(&after, Some("obj_owner"), None);
        }
        let calls = composer.land(ticket, CallKind::Epoch, Ok(json!({"promptEpoch":"epoch-2"})));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].params["target"], "obj_other");
        composer.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery":"message","message":"msg_other"})));
        assert!(!composer.can_retry());
        assert!(composer.banner().unwrap().contains("Remove the mentions to send"));
    }
}

#[test]
fn a_target_that_becomes_managed_at_either_send_boundary_keeps_the_command() {
    let before = owner_scene(json!({"command":["bash"]}));
    let after = managed_owner(Some(true));
    for after_epoch in [false, true] {
        let mut composer = owner_composer(&before);
        composer.commit_text(None, "/model @au");
        composer.press(&key("enter"));
        let draft = composer.text().to_owned();
        let (ticket, calls) = send(&mut composer);
        assert_eq!(calls[0].kind, CallKind::Epoch);

        composer.close();
        if !after_epoch {
            composer.sync_scene(&after, Some("obj_owner"), None);
        }
        let calls = composer.land(ticket, CallKind::Epoch, Ok(json!({"promptEpoch": "epoch-1"})));
        if after_epoch {
            let [call] = &calls[..] else { panic!("one prompt before the target attaches") };
            assert!(!call.writes_managed_command(&before));
            assert!(call.writes_managed_command(&after));
            composer.land(ticket, call.kind.clone(), Err(Fault::CommandMentions));
            composer.sync_scene(&after, Some("obj_owner"), None);
        } else {
            assert!(calls.is_empty());
        }
        assert_eq!(composer.text(), draft);
        assert_eq!(composer.tokens()[0].mention.tile(), "obj_note");
        assert!(!composer.can_retry());

        composer.remove_mention(0);
        composer.open();
        let (_, calls) = send_ready(&mut composer);
        assert_eq!(calls[0].params["text"], "/model");
    }
}

#[test]
fn a_closed_bar_names_where_a_mention_goes_also_after_a_look_at_another_board() {
    let scene = |board| {
        let object = |id, kind, title, y| json!({"id": id, "type": kind, "rev": 1, "z": 1,
            "frame": {"x": 0, "y": y, "w": 120, "h": 80}, "props": {"title": title, "agent": {"kind": "omp"}, "lifecycle": {"state": "idle"}}});
        let snapshot = json!({"board": board, "root": "/repo", "revision": 1, "objects": [
            object("obj_note", "note", "Audit log", 0), object("obj_omp", "terminal", "omp", 100), object("obj_docs", "terminal", "", 200),
        ]});
        super::Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    };
    let desk = scene("brd_desk");
    let mut composer = Composer::at(CLOCK);
    composer.sync_scene(&desk, None, None);
    assert_eq!(composer.toggle_mention(super::whole(desk.object("obj_note").unwrap())), Ok(true));
    composer.name_targets(&desk, Some("obj_note"));
    assert_eq!(composer.targets(), ["obj_omp"]);
    composer.terminal_focused("obj_docs", true);
    composer.sync_scene(&scene("brd_other"), None, None);
    composer.sync_scene(&desk, None, None);
    assert_eq!(composer.targets(), ["obj_docs"]);
}

#[test]
fn a_prompt_to_an_agent_that_waits_is_its_answer_and_goes_alone() {
    let scene = |docs| {
        let object = |id, kind, title, y, lifecycle| json!({"id": id, "type": kind, "rev": 1, "z": 1,
            "frame": {"x": 0, "y": y, "w": 120, "h": 80}, "props": {"title": title, "agent": {"kind": "omp"}, "lifecycle": lifecycle}});
        let snapshot = json!({"board": "brd_desk", "root": "/repo", "revision": 1, "objects": [
            object("obj_note", "note", "Audit log", 0, json!(null)),
            object("obj_omp", "terminal", "omp", 100, json!({"state": "working"})),
            object("obj_docs", "terminal", "docs", 200, docs),
        ]});
        super::Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    };
    let waits = scene(json!({"state": "blocked", "message": "May I delete build?"}));
    let mut composer = Composer::at(CLOCK);
    let says = |composer: &Composer| composer.first_asking().map(|one| format!("{} asks: {}", one.name, one.says));
    composer.open();
    composer.sync_scene(&waits, None, None);
    composer.set_targets(&["obj_docs"]);
    assert_eq!(says(&composer).as_deref(), Some("docs asks: May I delete build?"));
    composer.sync_scene(&scene(json!({"state": "working"})), None, None);
    assert_eq!(says(&composer), None);

    composer.sync_scene(&waits, None, None);
    composer.set_targets(&["obj_omp"]);
    assert_eq!((says(&composer), composer.answers()), (None, None), "no question stands over a prompt that goes to another");
    composer.commit_text(None, "yes @au");
    composer.press(&key("enter"));
    composer.set_targets(&["obj_docs"]);
    assert_eq!(composer.answers(), Some("docs"));
    composer.press(&key("cmd-enter"));
    assert!(composer.notice().unwrap().contains("no mentions"));
    assert_eq!((composer.tokens().len(), composer.prompt_calls()), (1, 0), "the draft is kept whole");

    composer.set_targets(&["obj_omp", "obj_docs"]);
    let (_, calls) = send_ready(&mut composer);
    let [prompt, answer] = &calls[..] else { panic!("one call for each target") };
    assert_eq!((prompt.params.get("answer"), prompt.params["staged"].as_array().unwrap().len()), (None, 1));
    assert_eq!((&answer.params["answer"], answer.params.get("staged")), (&json!(true), None));
    assert!(answer.written.is_empty());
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
    assert_eq!(composer.text(), "");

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
    assert_eq!(params["board"], "brd_desk");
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
        Some(Phase::Delivered { receipt, legacy: false }) => assert_eq!(receipt, "msg_once"),
        other => panic!("expected delivered, got {other:?}"),
    }
}

#[test]
fn reconcile_not_delivered_restores_the_draft_and_retry_is_a_new_send() {
    let mut composer = ready();
    composer.commit_text(None, "see @au");
    composer.press(&key("enter"));
    assert_eq!(composer.tokens().len(), 1);
    let (ticket, calls) = send_ready(&mut composer);
    assert!(calls[0].params.get("staged").is_some());
    assert_eq!(calls[0].params["viewer"], composer.viewer());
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
    let (ticket, probe) = composer.retry().unwrap();
    let calls = composer.land(
        ticket,
        probe[0].kind.clone(),
        Ok(json!({"promptEpoch": "epoch-2"})),
    );
    assert_eq!(calls[0].params["submission"]["epoch"], "epoch-2");
    assert_eq!(composer.prompt_calls(), 2);
    let new_id = calls[0].params["submission"]["id"].as_str().unwrap();
    assert_ne!(
        new_id,
        follow[0].params["submission"]["id"].as_str().unwrap()
    );
    composer.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery": "typed"})));
    assert_eq!(composer.executions(), 1);
    match composer.phase() {
        Some(Phase::Delivered { receipt, legacy: false }) => assert!(!receipt.is_empty()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn unknown_is_not_safe_to_resend_and_a_dropped_reply_is_not_delivered() {
    let mut composer = ready();
    composer.commit_text(None, "once");
    let (ticket, calls) = send_ready(&mut composer);
    let follow = composer.land(ticket, calls[0].kind.clone(), Err(Fault::Lost));
    composer.land(
        ticket,
        follow[0].kind.clone(),
        Ok(json!({"delivery": "unknown"})),
    );
    assert!(!composer.can_retry());
    assert!(composer.phase().is_some_and(|phase| matches!(
        phase,
        Phase::Unconfirmed { .. }
    )));
    assert!(composer.retry().is_err());
    assert_eq!(composer.prompt_calls(), 1);
    assert_eq!(composer.text(), "");
    composer.park(ticket, host("same"), 1);

    composer.clear_status();
    composer.commit_text(None, "before");
    let (ticket, calls) = send_ready(&mut composer);
    let follow = composer.land(ticket, calls[0].kind.clone(), Err(Fault::Unsent));
    assert!(follow.is_empty());
    assert_eq!(composer.executions(), 0);
    assert_eq!(composer.text(), "before");
    assert!(matches!(composer.phase(), Some(Phase::NotDelivered { .. })));
}

#[test]
fn an_unsupported_host_sends_once_without_reconciliation() {
    let mut composer = board();
    composer.open();
    composer.set_targets(&["obj_shell"]);
    composer.commit_text(None, "legacy");
    let (ticket, calls) = send(&mut composer);
    let calls = composer.land(
        ticket,
        calls[0].kind.clone(),
        Err(Fault::Refused {
            code: "invalid_params".into(),
            message: "unknown method agent.prompt_epoch".into(),
        }),
    );
    assert_eq!(calls.len(), 1);
    assert!(calls[0].params.get("submission").is_none());
    let follow = composer.land(ticket, calls[0].kind.clone(), Err(Fault::Lost));
    assert!(follow.is_empty());
    assert_eq!(composer.prompt_calls(), 1);
    assert_eq!(composer.text(), "legacy");
    assert!(!composer.can_retry());
    assert!(composer.retry().is_err());
    assert!(matches!(composer.press(&key("ctrl-enter")), Pressed::Handled));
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
    let (ticket, calls) = send_ready(&mut composer);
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
        Some(Phase::Delivered { receipt, legacy: true }) => assert_eq!(receipt, "typed"),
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
        .map(|token| token.mention.tile().to_owned())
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

fn host(name: &str) -> easl_desktop::Link {
    easl_desktop::Link::Relay(easl_desktop::Relay::command(name).unwrap())
}

#[test]
fn reconnect_checks_the_same_submission_only_on_a_new_connection_to_its_host() {
    let mut composer = ready();
    composer.commit_text(None, "once");
    let (ticket, prompts) = send_ready(&mut composer);
    composer.land(ticket, prompts[0].kind.clone(), Err(Fault::Lost));
    let original = host("original");
    composer.park(ticket, original.clone(), 10);
    composer.clear_status();
    assert!(composer.take_resume(&original, 10).is_none());
    assert!(composer.take_resume(&host("different"), 11).is_none());
    let (ticket, mut calls) = composer.take_resume(&original, 12).unwrap();
    assert_eq!(calls.len(), 1);
    let call = calls.pop().unwrap();
    let mut params = prompts[0].params.clone();
    params["reconcile"] = json!(true);
    assert_eq!(call.params, params);
    composer.land(ticket, call.kind, Ok(json!({"delivery": "typed"})));
    assert!(matches!(composer.phase(), Some(Phase::Delivered { .. })));
    assert_eq!(composer.prompt_calls(), 1);
    assert_eq!(composer.executions(), 1);
}

#[test]
fn first_sends_in_two_windows_use_unique_ids_and_keypress_time() {
    let mut first = ready();
    let mut second = ready();
    assert_ne!(first.viewer(), second.viewer());
    first.set_clock(CLOCK + 90_000);
    first.commit_text(None, "first");
    let (ticket, _) = send(&mut first);
    first.set_clock(CLOCK + 91_000);
    let one = first.land(ticket, CallKind::Epoch, Ok(json!({"promptEpoch": "new"})));
    second.commit_text(None, "second");
    let (_, two) = send_ready(&mut second);
    assert_eq!(
        one[0].params["submission"]["createdAt"],
        rfc3339(CLOCK + 90_000)
    );
    assert_eq!(one[0].params["submission"]["epoch"], "new");
    assert_ne!(
        one[0].params["submission"]["id"],
        two[0].params["submission"]["id"]
    );
}

#[test]
fn target_and_chips_are_frozen_then_refusal_restores_only_the_source_board() {
    let mut composer = ready();
    composer.commit_text(None, "approved @au");
    composer.press(&key("enter"));
    let (ticket, _) = send(&mut composer);
    composer.set_targets(&["obj_shell"]);
    composer.commit_text(None, "next draft");
    composer.sync_items(
        "brd_other",
        "/other",
        vec![item("obj_shell", "terminal", "zsh", 0.)],
        None,
    );
    composer.commit_text(None, "other board");
    let calls = composer.land(ticket, CallKind::Epoch, Ok(json!({"promptEpoch": "live"})));
    assert_eq!(calls[0].params["target"], "obj_omp");
    assert_eq!(calls[0].params["board"], "brd_desk");
    assert_eq!(calls[0].params["text"], "approved [1]");
    assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_note");
    composer.land(ticket, calls[0].kind.clone(), Err(Fault::Unsent));
    assert_eq!(composer.text(), "other board");
    assert!(composer.banner().is_none());
    assert!(!composer.can_retry());
    assert!(composer.retry().is_err());
    composer.sync_items(
        "brd_desk",
        "/repo",
        vec![
            item("obj_omp", "terminal", "omp", 0.),
            item("obj_shell", "terminal", "zsh", 1.),
        ],
        None,
    );
    assert_eq!(composer.prompt_text(), "approved [1] next draft");
    assert_eq!(composer.targets(), ["obj_shell"]);
    assert!(composer.can_retry());
    let (retry, probe) = composer.retry().unwrap();
    let calls = composer.land(retry, probe[0].kind.clone(), Ok(json!({"promptEpoch": "now"})));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params["target"], "obj_omp");
    assert_eq!(calls[0].params["board"], "brd_desk");
    assert_eq!(calls[0].params["text"], "approved [1]");
    assert_eq!(composer.text(), "next draft");
}

#[test]
fn removing_the_first_adjacent_marker_keeps_the_second_object_through_paste() {
    let mut composer = ready();
    composer.commit_text(None, "@au");
    composer.press(&key("enter"));
    composer.commit_text(None, "@src");
    composer.press(&key("enter"));
    assert_eq!(composer.text(), "\u{FFFC}\u{FFFC}");
    assert!(matches!(composer.press(&key("a")), Pressed::Input));
    composer.input.select(0..super::MARK.len_utf8());
    let Pressed::Paste(id) = composer.press(&key("ctrl-v")) else {
        panic!("paste")
    };
    composer.paste_landed(id, Some(Pasted::new("one\ntwo ".into())));
    assert_eq!(composer.prompt_text(), "one\ntwo [1]");
    let (_, calls) = send_ready(&mut composer);
    assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_code");
}

#[test]
fn typed_does_not_consume_private_chips_and_late_outcomes_are_idempotent() {
    let mut composer = ready();
    composer.commit_text(None, "@au");
    composer.press(&key("enter"));
    let (one, calls) = send_ready(&mut composer);
    let id = calls[0].params["staged"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    deliver(&mut composer, one, &calls);
    assert!(composer.tokens().is_empty());
    let viewer = composer.viewer().to_owned();
    let ids = [id];
    assert!(!composer.apply_receipt("composer.returned", "another", "obj_omp", &ids));
    assert!(!composer.apply_receipt("composer.returned", &viewer, "obj_shell", &ids));
    assert!(composer.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
    assert_eq!(composer.tokens()[0].mention.tile(), "obj_note");
    let (two, calls) = send_ready(&mut composer);
    let id = calls[0].params["staged"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(id, ids[0]);
    deliver(&mut composer, two, &calls);
    assert!(!composer.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
    assert!(composer.apply_receipt("composer.submitted", &viewer, "obj_omp", &[id]));
    assert!(composer.tokens().is_empty());
}

#[test]
fn mixed_outcomes_keep_only_refused_targets_for_retry() {
    for outcome in ["typed", "unknown"] {
        let mut composer = ready();
        composer.set_targets(&["obj_omp", "obj_shell"]);
        composer.commit_text(None, "approved");
        let (ticket, calls) = send_ready(&mut composer);
        composer.land(
            ticket, calls[1].kind.clone(),
            Err(Fault::Refused { code: "conflict".into(), message: "shell refused".into() }),
        );
        assert!(composer.banner().unwrap().contains("shell refused"));
        composer.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery": outcome})));
        composer.park(ticket, host("desk"), 1);
        let banner = composer.banner().unwrap();
        assert!(banner.contains("shell refused"), "{banner}");
        assert_eq!(banner.contains("Delivery unknown"), outcome == "unknown");
        assert_eq!(composer.text(), "approved");

        let (ticket, probe) = composer.retry().unwrap();
        let calls = composer.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch": "retry"})));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].params["target"], "obj_shell");
        assert_eq!(calls[0].params["text"], "approved");
    }
}

#[test]
fn a_resumed_receipt_cannot_inherit_a_legacy_loss_on_another_board() {
    let mut composer = ready();
    let original = host("original");
    composer.commit_text(None, "receipt-backed");
    let (ticket, calls) = send_ready(&mut composer);
    composer.land(ticket, calls[0].kind.clone(), Err(Fault::Lost));
    composer.park(ticket, original.clone(), 1);

    composer.sync_items("brd_second", "/second", vec![item("obj_omp", "terminal", "omp", 0.)], None);
    composer.set_targets(&["obj_omp"]);
    composer.commit_text(None, "legacy");
    let (ticket, probe) = send(&mut composer);
    let calls = composer.land(
        ticket, probe[0].kind.clone(),
        Err(Fault::Refused {
            code: "invalid_params".into(),
            message: "unknown method agent.prompt_epoch".into(),
        }),
    );
    composer.land(ticket, calls[0].kind.clone(), Err(Fault::Lost));
    assert!(!composer.can_retry());

    composer.sync_items("brd_desk", "/repo", vec![item("obj_omp", "terminal", "omp", 0.)], None);
    let (ticket, calls) = composer.take_resume(&original, 2).unwrap();
    composer.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery": "unknown"})));
    assert_eq!(composer.text(), "");
    assert!(composer.banner().unwrap().contains("Not safe to resend"));
    assert!(composer.retry().is_err());
    composer.park(ticket, original, 2);

    composer.sync_items("brd_second", "/second", vec![item("obj_omp", "terminal", "omp", 0.)], None);
    assert_eq!(composer.text(), "legacy");
    assert!(!composer.can_retry());
}

#[test]
fn a_refusal_during_paste_keeps_both_the_returned_text_and_the_paste() {
    let mut composer = ready();
    composer.commit_text(None, "@au");
    composer.press(&key("enter"));
    let (prior, prompts) = send_ready(&mut composer);
    deliver(&mut composer, prior, &prompts);
    let ids = [prompts[0].params["staged"][0]["id"].as_str().unwrap().to_owned()];
    let viewer = composer.viewer().to_owned();
    composer.commit_text(None, "refused");
    let (ticket, calls) = send_ready(&mut composer);
    composer.commit_text(None, "replace me");
    composer.input.select(0..10);
    let Pressed::Paste(id) = composer.press(&key("ctrl-v")) else { panic!("paste") };
    composer.land(ticket, calls[0].kind.clone(), Err(Fault::Unsent));
    assert!(composer.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
    assert!(composer.paste_landed(id, Some(Pasted::new("new\nlines".into()))));
    assert_eq!(composer.prompt_text(), "[1] refused new\nlines");
}

#[test]
fn a_chip_return_during_ime_preserves_the_marked_range() {
    let mut composer = ready();
    composer.commit_text(None, "@au");
    composer.press(&key("enter"));
    let (ticket, calls) = send_ready(&mut composer);
    deliver(&mut composer, ticket, &calls);
    let ids = [calls[0].params["staged"][0]["id"].as_str().unwrap().to_owned()];
    let viewer = composer.viewer().to_owned();
    composer.commit_text(None, "x");
    assert!(composer.compose(None, "文", None));
    assert!(composer.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
    assert_eq!(composer.composition().range(composer.input()), Some(1..2));
    assert_eq!(composer.visible(), "x文");
    composer.commit_text(None, "文");
    assert_eq!(composer.text(), "\u{FFFC} x文");
    assert_eq!(composer.tokens()[0].mention.tile(), "obj_note");
}

#[test]
fn a_refusal_keeps_a_whitespace_only_newer_draft() {
    let mut composer = ready();
    composer.commit_text(None, "refused");
    let (ticket, calls) = send_ready(&mut composer);
    composer.commit_text(None, " ");
    composer.press(&key("enter"));
    composer.commit_text(None, " ");
    composer.land(ticket, calls[0].kind.clone(), Err(Fault::Unsent));
    assert_eq!(composer.text(), "refused  \n ");
    composer.retry().unwrap();
    assert_eq!(composer.text(), " \n ");
}

#[test]
fn one_receipt_settles_two_sends_to_the_same_terminal() {
    for event in ["composer.returned", "composer.submitted"] {
        let mut composer = ready();
        let mut ids = Vec::new();
        for query in ["@au", "@src"] {
            composer.commit_text(None, query);
            composer.press(&key("enter"));
            let (ticket, calls) = send_ready(&mut composer);
            ids.push(calls[0].params["staged"][0]["id"].as_str().unwrap().to_owned());
            deliver(&mut composer, ticket, &calls);
        }
        let viewer = composer.viewer().to_owned();
        assert!(composer.apply_receipt(event, &viewer, "obj_omp", &ids));
        let restored: Vec<_> = composer.tokens().iter().map(|token| token.mention.tile()).collect();
        let expected = if event == "composer.returned" { &["obj_note", "obj_code"][..] } else { &[] };
        assert_eq!(restored, expected);
        assert!(!composer.apply_receipt(event, &viewer, "obj_omp", &ids));
        assert!(!composer.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
    }
}

#[test]
fn a_native_oversized_multiline_paste_refuses_without_replacing_selection() {
    let mut composer = ready();
    composer.commit_text(None, "keep the selected text");
    composer.input.select(9..17);
    let Pressed::Paste(id) = composer.press(&key("ctrl-v")) else { panic!("paste") };
    let paste = Pasted::new(format!("first\n{}", "x".repeat(NOTE_BYTES)));
    assert!(composer.paste_landed(id, Some(paste)));
    assert_eq!(composer.text(), "keep the selected text");
    assert_eq!(composer.input.selected(), "selected");
    assert!(composer.banner().unwrap().contains("Paste too large"));
}

fn park_mixed_receipts(composer: &mut Composer) -> easl_desktop::Link {
    composer.set_targets(&["obj_omp", "obj_shell"]);
    composer.commit_text(None, "approved");
    let (ticket, calls) = send_ready(composer);
    composer.land(ticket, calls[0].kind.clone(), Ok(json!({
        "delivery": "not-delivered", "error": {"message": "omp refused"}
    })));
    composer.land(ticket, calls[1].kind.clone(), Err(Fault::Lost));
    let original = host("desk");
    composer.park(ticket, original.clone(), 1);
    assert_eq!(composer.text(), "approved");
    assert!(composer.banner().unwrap().contains("Delivery unknown"));
    original
}

#[test]
fn standard_send_retries_only_refused_targets_until_the_restored_draft_is_edited() {
    for edit in [false, true] {
        let mut composer = ready();
        park_mixed_receipts(&mut composer);
        if edit {
            composer.commit_text(None, " again");
        }
        // The same target again is no edit.
        composer.list_targets(Some("obj_shell"));
        composer.pick_target("obj_shell");
        let (ticket, calls) = send_ready(&mut composer);
        let actual: Vec<_> = calls.iter().map(|call| (
            call.params["target"].as_str().unwrap(),
            call.params["text"].as_str().unwrap(),
        )).collect();
        let expected = if edit {
            &[("obj_omp", "approved again"), ("obj_shell", "approved again")][..]
        } else {
            &[("obj_omp", "approved")][..]
        };
        assert_eq!(actual, expected);
        deliver(&mut composer, ticket, &calls);
        assert_eq!(composer.text(), "");
    }
}

#[test]
fn a_second_refusal_after_reconnect_joins_the_original_retry() {
    let mut composer = ready();
    let original = park_mixed_receipts(&mut composer);
    let (ticket, calls) = composer.take_resume(&original, 2).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params["target"], "obj_shell");
    assert_eq!(calls[0].params["reconcile"], true);
    composer.land(ticket, calls[0].kind.clone(), Ok(json!({
        "delivery": "not-delivered", "error": {"message": "shell refused"}
    })));
    assert_eq!(composer.text(), "approved");
    let banner = composer.banner().unwrap();
    assert!(banner.contains("omp refused") && banner.contains("shell refused"), "{banner}");
    assert!(!banner.contains("Delivery unknown"), "{banner}");

    let (ticket, probe) = composer.retry().unwrap();
    let calls = composer.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch": "retry"})));
    let targets: Vec<_> = calls.iter().map(|call| call.params["target"].as_str().unwrap()).collect();
    assert_eq!(targets, ["obj_omp", "obj_shell"]);
    assert!(calls.iter().all(|call| call.params["text"] == "approved"));
    deliver(&mut composer, ticket, &calls);
    assert_eq!(composer.text(), "");
}

#[test]
fn an_older_refusal_preserves_its_draft_without_displacing_a_newer_delivery() {
    let mut composer = ready();
    composer.set_targets(&["obj_omp", "obj_shell"]);
    composer.commit_text(None, "previous");
    let (ticket, calls) = send_ready(&mut composer);
    composer.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery": "typed"})));
    composer.land(ticket, calls[1].kind.clone(), Err(Fault::Lost));
    let original = host("desk");
    composer.park(ticket, original.clone(), 1);

    composer.commit_text(None, "newer");
    let (ticket, calls) = send_ready(&mut composer);
    deliver(&mut composer, ticket, &calls);

    let (ticket, calls) = composer.take_resume(&original, 2).unwrap();
    assert_eq!(calls.len(), 1);
    composer.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery": "not-delivered"})));
    assert!(matches!(composer.phase(), Some(Phase::Delivered { .. })));
    assert_eq!(composer.text(), "previous");
    assert!(matches!(composer.press(&key("ctrl-enter")), Pressed::Handled));
    assert_eq!(composer.text(), "previous");
}

#[cfg(target_os = "linux")]
#[test]
fn a_late_refusal_keeps_home_and_reversed_selection_visible_when_painted() {
    use gpui::{AppContext as _, Context, IntoElement, Render, Window, WindowOptions};

    struct Field(Composer);

    impl Render for Field {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let composer = &self.0;
            crate::text_input::render(composer.input(), composer.composition().composing(), true, "")
        }
    }

    gpui_platform::headless().run(|cx| {
        for reversed in [false, true] {
            let mut composer = ready();
            composer.commit_text(None, "refused");
            let (ticket, calls) = send_ready(&mut composer);
            composer.commit_text(None, &"abcd".repeat(100));
            composer.press(&key("home"));
            if reversed {
                composer.press(&key("right"));
                composer.press(&key("shift-left"));
            }
            composer.land(ticket, calls[0].kind.clone(), Err(Fault::Unsent));
            let handle = cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| Field(composer))).unwrap();
            let window: gpui::AnyWindowHandle = handle.into();
            window.update(cx, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
            handle.update(cx, |field, _, _| {
                let input = field.0.input();
                assert_eq!(input.caret(), 8);
                assert_eq!(input.selected(), if reversed { "a" } else { "" });
                assert_eq!(input.reversed(), reversed);
                let shown = input.shown();
                assert!((shown.start..=shown.end).contains(&input.caret()));
            }).unwrap();
        }
        cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
    });
}

#[test]
fn clicking_a_picker_row_does_not_edit_the_marked_range() {
    let mut composer = ready();
    composer.commit_text(None, "@");
    assert!(composer.compose(None, "文", None));
    composer.cursor = composer.matches().iter().position(|&index| {
        composer.items[index].id == "obj_note"
    }).expect("Audit log is in the mention picker");
    composer.stage_cursor();
    assert_eq!(composer.composition().range(composer.input()), Some(1..2));
    assert_eq!(composer.visible(), "@文");
    assert!(composer.tokens().is_empty());
    composer.uncompose(false);
    composer.stage_cursor();
    assert_eq!(composer.prompt_text(), "[1]");
}

#[test]
fn clicking_chip_remove_during_a_paste_stays_removed_when_the_paste_lands() {
    let mut composer = ready();
    composer.commit_text(None, "@au");
    composer.press(&key("enter"));
    composer.commit_text(None, " next");
    let Pressed::Paste(id) = composer.press(&key("ctrl-v")) else { panic!("paste") };
    composer.remove_mention(0);
    assert_eq!(composer.prompt_text(), "next");
    assert!(composer.paste_landed(id, Some(Pasted::new(" draft".into()))));
    assert_eq!(composer.prompt_text(), "next draft");
    assert!(composer.tokens().is_empty());
}

#[test]
fn switching_boards_rolls_back_a_provisional_clipboard_deletion() {
    let mut composer = ready();
    composer.commit_text(None, "keep selected text");
    let start = composer.text().find("selected").unwrap();
    composer.input.select(start + "selected".len()..start);
    let Pressed::Paste(id) = composer.press(&key("ctrl-v")) else { panic!("paste") };
    composer.sync_items("brd_other", "/other", vec![], None);
    let oversized = Pasted::new(format!("first\n{}", "x".repeat(NOTE_BYTES)));
    assert!(!composer.paste_landed(id, Some(oversized)));
    assert_eq!(composer.text(), "");
    composer.sync_items("brd_desk", "/repo", vec![item("obj_omp", "terminal", "omp", 0.)], None);
    assert_eq!(composer.text(), "keep selected text");
    assert_eq!(composer.input.selected(), "selected");
    assert!(composer.input.reversed());
}

fn chip_id(call: &super::Call) -> String {
    call.params["staged"][0]["id"].as_str().unwrap().to_owned()
}

#[test]
fn a_sibling_refusal_and_return_keep_one_chip_in_its_submitted_position_in_either_order() {
    for (return_first, newer) in [true, false].into_iter()
        .flat_map(|first| ["", "next", " next"].map(|newer| (first, newer)))
    {
        let mut composer = ready();
        composer.set_targets(&["obj_omp", "obj_shell"]);
        composer.commit_text(None, "see @au");
        composer.press(&key("enter"));
        let original = composer.tokens()[0].id.clone();
        let (ticket, calls) = send_ready(&mut composer);
        composer.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery": "typed"})));
        composer.commit_text(None, newer);
        let ids = [chip_id(&calls[0])];
        let viewer = composer.viewer().to_owned();
        if return_first {
            assert!(composer.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        }
        composer.land(ticket, calls[1].kind.clone(), Err(Fault::Unsent));
        if !return_first {
            assert!(composer.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        }
        let expected = if newer.is_empty() { "see [1]".into() } else { format!("see [1] {newer}") };
        assert_eq!(composer.prompt_text(), expected);
        assert_eq!(composer.tokens().len(), 1);
        assert_eq!(composer.tokens()[0].id, original);
        assert_eq!(composer.tokens()[0].mention.tile(), "obj_note");
    }
}

#[test]
fn retry_consumes_only_its_restored_text_after_an_unrelated_chip_returns() {
    let mut composer = ready();
    composer.commit_text(None, "@au");
    composer.press(&key("enter"));
    let (prior, prompts) = send_ready(&mut composer);
    deliver(&mut composer, prior, &prompts);
    let ids = [chip_id(&prompts[0])];
    let viewer = composer.viewer().to_owned();

    composer.commit_text(None, "refused");
    let (ticket, calls) = send_ready(&mut composer);
    composer.commit_text(None, "next");
    composer.land(ticket, calls[0].kind.clone(), Err(Fault::Unsent));
    assert!(composer.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
    assert_eq!(composer.prompt_text(), "[1] refused next");

    let (ticket, probe) = composer.retry().unwrap();
    let calls = composer.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch": "retry"})));
    assert_eq!(calls[0].params["text"], "refused");
    assert!(calls[0].params.get("staged").is_none());
    deliver(&mut composer, ticket, &calls);
    assert_eq!(composer.prompt_text(), "[1] next");
    assert_eq!(composer.tokens()[0].mention.tile(), "obj_note");
}

#[test]
fn sending_a_recalled_prompt_leaves_a_returned_chip_in_the_live_draft() {
    let mut composer = ready();
    composer.commit_text(None, "@au");
    composer.press(&key("enter"));
    let (prior, prompts) = send_ready(&mut composer);
    deliver(&mut composer, prior, &prompts);
    let ids = [chip_id(&prompts[0])];
    let viewer = composer.viewer().to_owned();

    composer.commit_text(None, "plain");
    let (ticket, calls) = send_ready(&mut composer);
    deliver(&mut composer, ticket, &calls);
    composer.press(&key("up"));
    assert!(composer.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
    assert_eq!(composer.prompt_text(), "plain");

    let (ticket, calls) = send_ready(&mut composer);
    assert_eq!(calls[0].params["text"], "plain");
    assert!(calls[0].params.get("staged").is_none());
    deliver(&mut composer, ticket, &calls);
    assert_eq!(composer.prompt_text(), "[1]");
    assert_eq!(composer.tokens()[0].mention.tile(), "obj_note");
    assert!(!composer.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
}

#[test]
fn unfocused_snapshots_do_not_build_the_index_and_excerpts_are_bounded() {
    let reply = json!({
        "board": "brd_test", "root": "/repo", "revision": 1, "objects": [{
            "id": "obj_note", "type": "note", "rev": 1, "z": 1,
            "frame": {"x":0,"y":0,"w":200,"h":200},
            "props": {"title": "long", "markdown": "é\n".repeat(100_000)}
        }]
    })
    .to_string();
    let scene = easl_desktop::Scene::from_snapshot(serde_json::from_str(&reply).unwrap());
    let mut composer = Composer::at(CLOCK);
    composer.sync_scene(&scene, None, None);
    assert!(composer.items.is_empty());
    composer.open();
    composer.sync_scene(&scene, None, None);
    assert_eq!(composer.items[0].excerpt.chars().count(), 160);
    assert!(composer.items[0].excerpt.ends_with('…'));
    assert!(!composer.items[0].excerpt.contains('\n'));
}

#[test]
fn receipt_regression_clearing_status_preserves_safe_send_targets() {
    for change in ["none", "text", "targets"] {
        let mut composer = ready();
        park_mixed_receipts(&mut composer);
        composer.clear_status();
        assert!(composer.banner().is_none());
        assert_eq!(composer.text(), "approved");
        match change {
            "text" => assert!(composer.commit_text(None, " again")),
            "targets" => composer.set_targets(&["obj_shell"]),
            _ => {}
        }
        let (ticket, calls) = send_ready(&mut composer);
        let targets: Vec<_> = calls.iter().map(|call| call.params["target"].as_str().unwrap()).collect();
        let expected = match change {
            "text" => &["obj_omp", "obj_shell"][..],
            "targets" => &["obj_shell"][..],
            _ => &["obj_omp"][..],
        };
        assert_eq!(targets, expected, "{change}");
        deliver(&mut composer, ticket, &calls);
        assert_eq!(composer.text(), "");
    }
}

#[test]
fn receipt_regression_second_refusal_after_retry_restores_only_the_parked_target() {
    let mut composer = ready();
    let original = park_mixed_receipts(&mut composer);
    let (ticket, calls) = send_ready(&mut composer);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params["target"], "obj_omp");
    deliver(&mut composer, ticket, &calls);

    let (ticket, checks) = composer.take_resume(&original, 2).unwrap();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].params["target"], "obj_shell");
    assert_eq!(checks[0].params["reconcile"], true);
    composer.land(ticket, checks[0].kind.clone(), Ok(json!({
        "delivery": "not-delivered", "error": {"message": "shell refused"}
    })));
    assert_eq!(composer.text(), "approved");
    let banner = composer.banner().unwrap();
    assert!(banner.contains("shell refused") && !banner.contains("omp refused"), "{banner}");
    assert!(composer.can_retry());
    let (ticket, probe) = composer.retry().unwrap();
    let calls = composer.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch": "retry-shell"})));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params["target"], "obj_shell");
    assert_eq!(calls[0].params["text"], "approved");
    deliver(&mut composer, ticket, &calls);
    assert_eq!(composer.text(), "");
}

#[test]
fn receipt_regression_recalled_prompt_caret_moves_keep_the_returned_chip() {
    for movement in ["left", "right", "home", "end"] {
        let mut composer = ready();
        composer.commit_text(None, "@au");
        composer.press(&key("enter"));
        let (ticket, calls) = send_ready(&mut composer);
        let ids = [chip_id(&calls[0])];
        deliver(&mut composer, ticket, &calls);

        composer.commit_text(None, "plain");
        let (ticket, calls) = send_ready(&mut composer);
        deliver(&mut composer, ticket, &calls);
        composer.press(&key("up"));
        let viewer = composer.viewer().to_owned();
        assert!(composer.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        composer.press(&key(movement));
        let (ticket, calls) = send_ready(&mut composer);
        assert_eq!(calls[0].params["text"], "plain");
        assert!(calls[0].params.get("staged").is_none());
        deliver(&mut composer, ticket, &calls);
        assert_eq!(composer.prompt_text(), "[1]", "{movement}");
        assert_eq!(composer.tokens()[0].mention.tile(), "obj_note");
        assert!(!composer.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
    }
}

#[test]
fn receipt_regression_sibling_chip_returns_do_not_duplicate_after_paste_rollback() {
    let mut composer = ready();
    composer.sync_items("brd_desk", "/repo", vec![
        item("obj_note", "note", "Audit log", 10.),
        item("obj_omp", "terminal", "omp A", 30.),
        item("obj_shell", "terminal", "omp B", 40.),
    ], None);
    composer.set_targets(&["obj_omp", "obj_shell"]);
    composer.commit_text(None, "@au");
    composer.press(&key("enter"));
    let original = composer.tokens()[0].id.clone();
    let (ticket, calls) = send_ready(&mut composer);
    deliver(&mut composer, ticket, &calls);
    let viewer = composer.viewer().to_owned();
    assert!(composer.apply_receipt("composer.returned", &viewer, "obj_omp", &[chip_id(&calls[0])]));
    assert_eq!(composer.prompt_text(), "[1]");
    composer.press(&key("ctrl-a"));
    let Pressed::Paste(id) = composer.press(&key("ctrl-v")) else { panic!("paste") };
    assert!(composer.apply_receipt("composer.returned", &viewer, "obj_shell", &[chip_id(&calls[1])]));
    let oversized = Pasted::new(format!("first\n{}", "x".repeat(NOTE_BYTES)));
    assert!(composer.paste_landed(id, Some(oversized)));
    let ids: Vec<_> = composer.tokens().iter().map(|token| &token.id).collect();
    assert_eq!(ids, [&original], "draft: {:?}", composer.prompt_text());
    assert_eq!(composer.prompt_text(), "[1]");
}

#[test]
fn r5_partial_retry_must_not_reauthorize_an_already_delivered_target() {
    for reconcile_early in [false, true] {
        let mut c = ready();
        c.sync_items("brd_desk", "/repo", vec![
            item("a", "terminal", "omp A", 1.),
            item("c", "terminal", "omp C", 2.),
            item("b", "terminal", "omp B", 3.),
        ], None);
        c.set_targets(&["a", "c", "b"]);
        c.commit_text(None, "approved");
        let (ticket, calls) = send_ready(&mut c);
        let refused = json!({"delivery":"not-delivered"});
        c.land(ticket, calls[0].kind.clone(), Ok(refused.clone()));
        c.land(ticket, calls[1].kind.clone(), Ok(refused.clone()));
        c.land(ticket, calls[2].kind.clone(), Err(Fault::Lost));
        let h = host("desk");
        c.park(ticket, h.clone(), 1);
        c.clear_status();

        let (ticket, calls) = send_ready(&mut c);
        assert_eq!(calls.iter().map(|x| &x.params["target"]).collect::<Vec<_>>(), ["a", "c"]);
        c.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery":"typed"})));
        c.land(ticket, calls[1].kind.clone(), Ok(refused.clone()));
        if !reconcile_early {
            let (ticket, calls) = send_ready(&mut c);
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].params["target"], "c");
            deliver(&mut c, ticket, &calls);
        }
        let (ticket, calls) = c.take_resume(&h, 2).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].params["target"], "b");
        assert_eq!(calls[0].params["reconcile"], true);
        c.land(ticket, calls[0].kind.clone(), Ok(refused));
        assert_eq!(c.text(), "approved");
        let (ticket, calls) = send_ready(&mut c);
        let expected = if reconcile_early { &["c", "b"][..] } else { &["b"][..] };
        assert_eq!(calls.iter().map(|x| &x.params["target"]).collect::<Vec<_>>(), expected);
        deliver(&mut c, ticket, &calls);
        assert_eq!(c.text(), "");
        assert!(!c.can_retry());
    }
}

#[test]
fn r5_retry_that_refuses_again_must_not_swallow_sibling_refusal() {
    let mut c = ready();
    let h = park_mixed_receipts(&mut c);
    let (ticket, probe) = c.retry().unwrap();
    let calls = c.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch": "retry"})));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params["target"], "obj_omp");
    c.land(ticket, calls[0].kind.clone(), Ok(json!({
        "delivery":"not-delivered","error":{"message":"A again"}
    })));
    let (ticket, calls) = c.take_resume(&h, 2).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params["target"], "obj_shell");
    c.land(ticket, calls[0].kind.clone(), Ok(json!({
        "delivery":"not-delivered","error":{"message":"B refused"}
    })));
    let (ticket, calls) = send_ready(&mut c);
    deliver(&mut c, ticket, &calls);
    assert_eq!(calls.iter().map(|x| &x.params["target"]).collect::<Vec<_>>(), ["obj_omp", "obj_shell"]);
    assert_eq!(c.text(), "");
    assert!(!c.can_retry());
}

#[test]
fn r5_receipt_waits_for_clipboard_replay_before_discarding_a_return() {
    for delayed in [false, true] {
        let mut c = ready();
        c.sync_items("brd_desk", "/repo", vec![
            item("obj_note", "note", "Audit log", 10.),
            item("a", "terminal", "omp A", 30.),
            item("b", "terminal", "omp B", 40.),
        ], None);
        c.set_targets(&["a", "b"]);
        c.commit_text(None, "@au");
        c.press(&key("enter"));
        let orig = c.tokens()[0].id.clone();
        let (ticket, calls) = send_ready(&mut c);
        deliver(&mut c, ticket, &calls);
        let v = c.viewer().to_owned();
        assert!(c.apply_receipt("composer.returned", &v, "a", &[chip_id(&calls[0])]));
        c.press(&key("home"));
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
        if !delayed {
            assert!(c.paste_landed(id, Some(Pasted::new("x".to_string()))));
        }
        for k in ["home", "right", "delete"] {
            c.press(&key(k));
        }
        assert!(c.apply_receipt("composer.returned", &v, "b", &[chip_id(&calls[1])]));
        if delayed {
            assert!(c.paste_landed(id, Some(Pasted::new("x".to_string()))));
        }
        assert!(!c.apply_receipt("composer.returned", &v, "b", &[chip_id(&calls[1])]));
        assert_eq!(c.prompt_text(), "[1] x", "delayed={delayed}");
        assert_eq!(c.tokens()[0].id, orig);
    }
}

#[test]
fn r5_refused_paste_into_recall_preserves_unrelated_live_draft() {
    for return_during_paste in [false, true] {
        let mut c = ready();
        c.commit_text(None, "@au");
        c.press(&key("enter"));
        let original = c.tokens()[0].id.clone();
        let (ticket, calls) = send_ready(&mut c);
        let ids = [chip_id(&calls[0])];
        deliver(&mut c, ticket, &calls);
        c.commit_text(None, "plain");
        let (ticket, calls) = send_ready(&mut c);
        deliver(&mut c, ticket, &calls);
        c.press(&key("up"));
        let v = c.viewer().to_owned();
        if !return_during_paste {
            assert!(c.apply_receipt("composer.returned", &v, "obj_omp", &ids));
        }
        c.press(&key("ctrl-a"));
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
        if return_during_paste {
            assert!(c.apply_receipt("composer.returned", &v, "obj_omp", &ids));
        }
        assert!(c.paste_landed(id, Some(Pasted::new(format!("first\n{}", "x".repeat(NOTE_BYTES))))));
        assert_eq!(c.text(), "plain");
        let (ticket, calls) = send_ready(&mut c);
        assert_eq!(calls[0].params["text"], "plain");
        assert!(calls[0].params.get("staged").is_none());
        deliver(&mut c, ticket, &calls);
        assert!(!c.apply_receipt("composer.returned", &v, "obj_omp", &ids));
        assert_eq!(c.prompt_text(), "[1]");
        assert_eq!(c.tokens()[0].id, original);
    }
}

#[test]
fn r6_deselect_during_refused_paste_does_not_send_to_an_unselected_terminal() {
    let mut c = ready();
    c.commit_text(None, "approved");
    let (ticket, calls) = send_ready(&mut c);
    c.land(ticket, calls[0].kind.clone(), Err(Fault::Unsent));
    c.clear_status();
    c.press(&key("ctrl-a"));
    let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
    c.toggle_target("obj_omp");
    assert!(c.targets().is_empty());
    c.paste_landed(id, Some(Pasted::new("x".repeat(NOTE_BYTES + 1))));
    assert_eq!(c.text(), "approved");
    if let Pressed::Send(ticket, probe) = c.press(&key("ctrl-enter")) {
        let calls = c.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch":"ok"})));
        panic!(
            "No target selected, but Send issued {:?}",
            calls.iter().map(|call| &call.params["target"]).collect::<Vec<_>>()
        );
    }
}

#[test]
fn r6_target_edit_during_paste_cannot_restore_implicit_retry() {
    for targets in [&["obj_shell"][..], &["obj_omp", "obj_shell"]] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "approved");
        let (ticket, calls) = send_ready(&mut c);
        c.land(ticket, calls[0].kind.clone(), Err(Fault::Unsent));
        c.land(ticket, calls[1].kind.clone(), Ok(json!({"delivery":"typed"})));
        c.clear_status();
        c.press(&key("ctrl-a"));
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
        c.set_targets(&[]);
        c.set_targets(targets);
        c.paste_landed(id, None);
        assert_eq!(c.text(), "approved");
        let (ticket, calls) = send_ready(&mut c);
        let sent: Vec<_> = calls.iter().map(|call| call.params["target"].as_str().unwrap()).collect();
        assert_eq!(sent, targets);
        deliver(&mut c, ticket, &calls);
    }
}

#[test]
fn r6_scene_pruning_a_refused_target_does_not_retry_it_on_send() {
    let mut c = ready();
    c.set_targets(&["obj_omp", "obj_shell"]);
    c.commit_text(None, "approved");
    let (ticket, calls) = send_ready(&mut c);
    c.land(ticket, calls[0].kind.clone(), Err(Fault::Unsent));
    c.land(ticket, calls[1].kind.clone(), Ok(json!({"delivery":"typed"})));
    c.sync_items("brd_desk", "/repo", vec![item("obj_shell", "terminal", "zsh", 40.)], None);
    assert_eq!(c.targets(), ["obj_shell"]);
    assert!(matches!(c.press(&key("ctrl-enter")), Pressed::Handled));
    assert_eq!(c.text(), "approved");
}

#[test]
fn r6_ime_cancel_after_clipboard_commit_keeps_the_edited_recalled_draft() {
    let mut c = ready();
    c.commit_text(None, "plain");
    let (ticket, calls) = send_ready(&mut c);
    deliver(&mut c, ticket, &calls);
    c.press(&key("up"));
    let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
    assert!(c.compose(None, "文", None));
    c.paste_landed(id, Some(Pasted::new(" pasted".into())));
    assert_eq!(c.text(), "plain pasted");
    c.press(&key("escape"));
    assert_eq!(c.text(), "plain pasted");
    c.press(&key("down"));
    assert_eq!(c.text(), "plain pasted");
}

#[test]
fn r6_platform_ime_cancel_after_paste_keeps_the_edited_recalled_draft() {
    for cancel in ["unmark", "empty mark", "empty commit", "backspace"] {
        let mut c = ready();
        c.commit_text(None, "plain");
        let (ticket, calls) = send_ready(&mut c);
        deliver(&mut c, ticket, &calls);
        c.press(&key("up"));
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
        c.compose(None, "文", None);
        c.paste_landed(id, Some(Pasted::new(" pasted".into())));
        match cancel {
            "unmark" => { c.uncompose(false); }
            "empty mark" => { c.compose(None, "", None); }
            "empty commit" => { c.commit_text(None, ""); }
            _ => { c.press(&key("backspace")); }
        }
        c.press(&key("down"));
        assert_eq!(c.text(), "plain pasted", "{cancel}");
    }
}

#[test]
fn r6_ime_commit_and_paste_rollback_settle_in_either_order() {
    for paste_first in [false, true] {
        for commit in [false, true] {
            let mut c = ready();
            c.commit_text(None, "plain");
            let (ticket, calls) = send_ready(&mut c);
            deliver(&mut c, ticket, &calls);
            c.press(&key("up"));
            let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
            c.compose(None, "文", None);
            if paste_first {
                c.paste_landed(id, None);
            }
            c.uncompose(commit);
            if !paste_first {
                c.paste_landed(id, None);
            }
            assert_eq!(c.text(), if commit { "plain文" } else { "plain" });
            c.press(&key("down"));
            assert_eq!(c.text(), if commit { "plain文" } else { "" });
        }
    }
}

#[test]
fn r6_history_down_after_eviction_shows_the_new_delivery() {
    let mut c = ready();
    for i in 1..=100 {
        c.commit_text(None, &format!("prompt {i}"));
        let (ticket, calls) = send_ready(&mut c);
        deliver(&mut c, ticket, &calls);
    }
    c.commit_text(None, "prompt 101");
    let (ticket, calls) = send_ready(&mut c);
    c.press(&key("up"));
    assert_eq!(c.text(), "prompt 100");
    deliver(&mut c, ticket, &calls);
    c.press(&key("down"));
    assert_eq!(c.text(), "prompt 101");
    c.press(&key("down"));
    assert_eq!(c.text(), "");
}

#[test]
fn r6_evicted_recall_stays_pinned_then_steps_to_oldest_retained() {
    let mut c = ready();
    for i in 1..=100 {
        c.commit_text(None, &format!("prompt {i}"));
        let (ticket, calls) = send_ready(&mut c);
        deliver(&mut c, ticket, &calls);
    }
    c.commit_text(None, "prompt 101");
    let (ticket, calls) = send_ready(&mut c);
    for _ in 0..100 {
        c.press(&key("up"));
    }
    assert_eq!(c.text(), "prompt 1");
    deliver(&mut c, ticket, &calls);
    c.press(&key("up"));
    assert_eq!(c.text(), "prompt 1");
    c.press(&key("down"));
    assert_eq!(c.text(), "prompt 2");
    c.press(&key("down"));
    assert_eq!(c.text(), "prompt 3");
}

#[test]
fn r6_late_refusal_with_reused_chip_does_not_leave_retried_text_in_the_draft() {
    let mut c = ready();
    c.set_targets(&["obj_omp", "obj_shell"]);
    c.commit_text(None, "first @au");
    c.press(&key("enter"));
    let original = c.tokens()[0].id.clone();
    let (ticket, calls) = send_ready(&mut c);
    c.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery":"typed"})));
    c.land(ticket, calls[1].kind.clone(), Err(Fault::Lost));
    let h = host("desk");
    c.park(ticket, h.clone(), 1);

    c.press(&key("up"));
    c.commit_text(None, " second");
    let (ticket, calls) = send_ready(&mut c);
    assert_eq!(calls[0].params["text"], "first [1] second");
    c.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery":"typed"})));
    c.land(ticket, calls[1].kind.clone(), Ok(json!({"delivery":"not-delivered"})));
    assert_eq!(c.prompt_text(), "first [1] second");

    let (ticket, checks) = c.take_resume(&h, 2).unwrap();
    c.land(ticket, checks[0].kind.clone(), Ok(json!({"delivery":"not-delivered"})));
    let (ticket, probe) = c.retry().unwrap();
    let calls = c.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch":"ok"})));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params["target"], "obj_shell");
    assert_eq!(calls[0].params["text"], "first [1] second");
    deliver(&mut c, ticket, &calls);
    assert_eq!(c.tokens()[0].id, original);
    assert_eq!(c.prompt_text(), "first [1]");
    assert_eq!(c.text(), "first \u{FFFC}");
}

#[test]
fn r6_retry_moves_shared_chips_back_to_the_earlier_refusal() {
    for surrounding_text in [false, true] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, if surrounding_text { "first @au" } else { "@au" });
        c.press(&key("enter"));
        c.commit_text(None, "@src");
        c.press(&key("enter"));
        if surrounding_text {
            c.commit_text(None, " tail ");
        }
        let original = c.text().to_owned();
        let ids: Vec<_> = c.tokens().iter().map(|chip| chip.id.clone()).collect();
        let h = host("desk");
        let (ticket, calls) = send_ready(&mut c);
        c.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery":"typed"})));
        c.land(ticket, calls[1].kind.clone(), Err(Fault::Lost));
        c.park(ticket, h.clone(), 1);

        c.press(&key("up"));
        c.commit_text(None, " second");
        let (ticket, calls) = send_ready(&mut c);
        let newer = calls[0].params["text"].clone();
        c.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery":"typed"})));
        c.land(ticket, calls[1].kind.clone(), Err(Fault::Lost));
        c.park(ticket, h.clone(), 1);
        for _ in 0..2 {
            let (ticket, checks) = c.take_resume(&h, 2).unwrap();
            c.land(ticket, checks[0].kind.clone(), Ok(json!({"delivery":"not-delivered"})));
        }

        let (ticket, probe) = c.retry().unwrap();
        let calls = c.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch":"ok"})));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].params["target"], "obj_shell");
        assert_eq!(calls[0].params["text"], newer);
        deliver(&mut c, ticket, &calls);
        assert_eq!(c.text(), original);
        assert!(c.tokens().iter().map(|chip| &chip.id).eq(&ids));
    }
}

#[test]
fn r7_retry_keeps_a_shared_chip_in_the_users_edited_draft() {
    let mut c = ready();
    c.set_targets(&["obj_omp", "obj_shell"]);
    c.commit_text(None, "first @au");
    c.press(&key("enter"));
    let chip = c.tokens()[0].id.clone();
    let (ticket, calls) = send_ready(&mut c);
    c.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery":"typed"})));
    c.land(ticket, calls[1].kind.clone(), Err(Fault::Lost));
    let h = host("desk");
    c.park(ticket, h.clone(), 1);
    c.press(&key("up"));
    c.commit_text(None, " next");
    assert_eq!(c.prompt_text(), "first [1] next");

    let (ticket, checks) = c.take_resume(&h, 2).unwrap();
    c.land(ticket, checks[0].kind.clone(), Ok(json!({"delivery":"not-delivered"})));
    let (ticket, epoch) = c.retry().unwrap();
    let calls = c.land(ticket, epoch[0].kind.clone(), Ok(json!({"promptEpoch":"ok"})));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params["target"], "obj_shell");
    assert_eq!(calls[0].params["text"], "first [1]");
    deliver(&mut c, ticket, &calls);
    assert_eq!(c.prompt_text(), "first [1] next");
    assert_eq!(c.tokens()[0].id, chip);
}

#[test]
fn r7_editing_recall_keeps_a_returned_chip_in_either_receipt_order() {
    for early in [false, true] {
        let mut c = ready();
        c.commit_text(None, "@au");
        c.press(&key("enter"));
        let (ticket, calls) = send_ready(&mut c);
        let ids = [chip_id(&calls[0])];
        deliver(&mut c, ticket, &calls);
        c.commit_text(None, "plain");
        let (ticket, calls) = send_ready(&mut c);
        deliver(&mut c, ticket, &calls);
        c.press(&key("up"));
        let viewer = c.viewer().to_owned();
        if early {
            assert!(c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        }
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
        c.compose(None, "文", None);
        if !early {
            assert!(c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        }
        c.paste_landed(id, Some(Pasted::new(" edited".into())));
        c.press(&key("escape"));
        let (ticket, calls) = send_ready(&mut c);
        assert_eq!(calls[0].params["text"], "[1] plain edited", "early={early}");
        assert_eq!(calls[0].params["staged"].as_array().unwrap().len(), 1);
        assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_note");
        deliver(&mut c, ticket, &calls);
        assert!(!c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        assert!(c.tokens().is_empty());
    }
}

#[test]
fn r7_displaced_adjacent_chips_follow_draft_edits_or_go_with_deleted_text() {
    for replace_span in [false, true] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "élan @au");
        c.press(&key("enter"));
        c.commit_text(None, "@src");
        c.press(&key("enter"));
        c.commit_text(None, "  tail");
        let chips = c.tokens().to_vec();
        let h = host("desk");
        let (ticket, calls) = send_ready(&mut c);
        c.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery":"typed"})));
        c.land(ticket, calls[1].kind.clone(), Err(Fault::Lost));
        c.park(ticket, h.clone(), 1);
        c.press(&key("up"));
        c.commit_text(None, " draft");
        assert_eq!(c.text(), "élan \u{FFFC}\u{FFFC}  tail draft");

        let (ticket, checks) = c.take_resume(&h, 2).unwrap();
        c.land(ticket, checks[0].kind.clone(), Ok(json!({"delivery":"not-delivered"})));
        let start = c.text().rfind("élan").unwrap();
        if replace_span {
            c.input.select(start..c.text().len());
            c.commit_text(None, "replacement");
        } else {
            c.input.select(start..start + "é".len());
            c.commit_text(None, "世界");
        }
        c.clear_status();
        let (ticket, probe) = c.retry().unwrap();
        let calls = c.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch":"ok"})));
        assert_eq!(calls[0].params["target"], "obj_shell");
        assert_eq!(calls[0].params["text"], "élan [1][2]  tail");
        deliver(&mut c, ticket, &calls);
        if replace_span {
            assert_eq!(c.text(), "replacement");
            assert!(c.tokens().is_empty());
        } else {
            assert_eq!(c.text(), "世界lan \u{FFFC}\u{FFFC}  tail draft");
            assert_eq!(c.tokens(), chips);
        }
    }
}

#[test]
fn r7_typing_and_paste_promote_recall_with_one_copy_of_a_returned_chip() {
    for during_paste in [None, Some(false), Some(true)] {
        let mut c = ready();
        c.commit_text(None, "@au");
        c.press(&key("enter"));
        let chip = c.tokens()[0].clone();
        let (ticket, calls) = send_ready(&mut c);
        let ids = [chip_id(&calls[0])];
        deliver(&mut c, ticket, &calls);
        if during_paste.is_none() {
            c.commit_text(None, "plain");
            let (ticket, calls) = send_ready(&mut c);
            deliver(&mut c, ticket, &calls);
        }
        c.press(&key("up"));
        let viewer = c.viewer().to_owned();
        if during_paste != Some(true) {
            assert!(c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        }
        if let Some(during_paste) = during_paste {
            let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
            if during_paste {
                assert!(c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
            }
            assert!(c.paste_landed(id, Some(Pasted::new(" edited".into()))));
        } else {
            c.commit_text(None, " edited");
        }
        let expected = if during_paste.is_some() { "[1] edited" } else { "[1] plain edited" };
        assert_eq!(c.prompt_text(), expected);
        assert_eq!(c.tokens(), &[chip]);
    }
}

#[test]
fn r7_late_refusal_survives_recall_edit_before_or_during_input() {
    for (edit, early) in [("typing", true), ("paste", true), ("paste", false), ("ime", true), ("ime", false)] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "first @au");
        c.press(&key("enter"));
        let chip = c.tokens()[0].clone();
        let h = host("desk");
        let (ticket, calls) = send_ready(&mut c);
        c.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery":"typed"})));
        c.land(ticket, calls[1].kind.clone(), Err(Fault::Lost));
        c.park(ticket, h.clone(), 1);
        c.press(&key("up"));

        let (ticket, checks) = c.take_resume(&h, 2).unwrap();
        let refuse = |c: &mut Composer| {
            c.land(ticket, checks[0].kind.clone(), Ok(json!({"delivery":"not-delivered"})));
        };
        if early {
            refuse(&mut c);
        }
        match edit {
            "paste" => {
                let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
                if !early {
                    refuse(&mut c);
                }
                assert!(c.paste_landed(id, Some(Pasted::new(" edited".into()))));
            }
            "ime" => {
                c.compose(None, "編", None);
                if !early {
                    refuse(&mut c);
                }
                c.commit_text(None, " edited");
            }
            _ => {
                c.commit_text(None, " edited");
            }
        }
        assert_eq!(c.prompt_text(), "first [1] first edited", "{edit}, early={early}");
        assert_eq!(c.tokens(), std::slice::from_ref(&chip));
        let (ticket, probe) = c.retry().unwrap();
        let calls = c.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch":"ok"})));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].params["target"], "obj_shell");
        assert_eq!(calls[0].params["text"], "first [1]");
        deliver(&mut c, ticket, &calls);
        assert_eq!(c.prompt_text(), "first [1] edited");
        assert_eq!(c.tokens(), &[chip]);
    }
}

#[test]
fn r7_retry_during_recall_consumes_only_its_waiting_refusal() {
    let mut c = ready();
    c.commit_text(None, "@au");
    c.press(&key("enter"));
    let (ticket, calls) = send_ready(&mut c);
    let ids = [chip_id(&calls[0])];
    deliver(&mut c, ticket, &calls);
    c.set_targets(&["obj_omp", "obj_shell"]);
    c.commit_text(None, "first");
    let (ticket, calls) = send_ready(&mut c);
    c.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery":"typed"})));
    c.press(&key("up"));
    let viewer = c.viewer().to_owned();
    assert!(c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
    c.land(ticket, calls[1].kind.clone(), Err(Fault::Unsent));

    let (ticket, probe) = c.retry().unwrap();
    let calls = c.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch":"ok"})));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params["target"], "obj_shell");
    assert_eq!(calls[0].params["text"], "first");
    deliver(&mut c, ticket, &calls);
    c.commit_text(None, " edited");
    assert_eq!(c.prompt_text(), "[1] first edited");
    assert_eq!(c.tokens()[0].mention.tile(), "obj_note");
}

#[test]
fn r8_return_ownership_survives_retry_inside_and_outside_recall() {
    for (return_first, recall, suffix) in [false, true].into_iter()
        .flat_map(|first| [None, Some(false), Some(true)].map(|recall| (first, recall, "")))
        .chain([(false, None, "next")])
    {
        let mut c = ready();
        c.commit_text(None, "@au");
        c.press(&key("enter"));
        let original = c.tokens()[0].clone();
        let (ticket, first) = send_ready(&mut c);
        let ids = [chip_id(&first[0])];
        deliver(&mut c, ticket, &first);
        c.press(&key("up"));
        c.commit_text(None, " second");
        c.set_targets(&["obj_omp", "obj_shell"]);
        let (ticket, second) = send_ready(&mut c);
        c.land(ticket, second[0].kind.clone(), Ok(json!({"delivery":"typed"})));
        if recall.is_some() {
            c.press(&key("up"));
        }
        let viewer = c.viewer().to_owned();
        if return_first {
            assert!(c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        }
        c.land(ticket, second[1].kind.clone(), Err(Fault::Unsent));
        if !return_first {
            assert!(c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        }
        if recall == Some(false) {
            c.press(&key("down"));
            assert_eq!(c.prompt_text(), "[1] second");
        }
        if !suffix.is_empty() {
            c.press(&key("end"));
            c.commit_text(None, suffix);
        }
        let (ticket, probe) = c.retry().unwrap();
        let calls = c.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch":"ok"})));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].params["target"], "obj_shell");
        assert_eq!(calls[0].params["text"], "[1] second");
        deliver(&mut c, ticket, &calls);
        if recall == Some(true) {
            c.press(&key("down"));
        }
        assert!(!c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        let suffix = if suffix.is_empty() { "" } else { " next" };
        assert_eq!(c.text(), format!("\u{FFFC}{suffix}"), "return_first={return_first}, recall={recall:?}");
        assert_eq!(c.tokens(), std::slice::from_ref(&original));
    }
}

#[test]
fn r8_return_next_to_a_displaced_chip_keeps_the_separator_across_retry() {
    for returns in [0, 1, 2, 3] {
        let mut c = ready();
        c.commit_text(None, "@src");
        c.press(&key("enter"));
        let other = c.tokens()[0].clone();
        let (ticket, earlier) = send_ready(&mut c);
        let ids = [chip_id(&earlier[0])];
        deliver(&mut c, ticket, &earlier);
        c.commit_text(None, "@zsh");
        c.press(&key("enter"));
        let third = c.tokens()[0].clone();
        let (ticket, earlier) = send_ready(&mut c);
        let third_ids = [chip_id(&earlier[0])];
        deliver(&mut c, ticket, &earlier);

        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "first @au");
        c.press(&key("enter"));
        let shared = c.tokens()[0].clone();
        let (ticket, calls) = send_ready(&mut c);
        c.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery":"typed"})));
        c.press(&key("up"));
        c.input.select(0.."first ".len());
        c.press(&key("backspace"));
        assert_eq!(c.prompt_text(), "[1]");
        let viewer = c.viewer().to_owned();
        if returns == 3 {
            assert!(c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        }
        c.land(ticket, calls[1].kind.clone(), Err(Fault::Unsent));
        if matches!(returns, 1 | 2) {
            assert!(c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        }
        if returns == 2 {
            assert!(c.apply_receipt("composer.returned", &viewer, "obj_omp", &third_ids));
        }
        let (ticket, probe) = c.retry().unwrap();
        let calls = c.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch":"ok"})));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].params["target"], "obj_shell");
        assert_eq!(calls[0].params["text"], "first [1]");
        deliver(&mut c, ticket, &calls);
        if returns == 0 {
            assert!(c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        }
        let expected = if returns == 2 {
            assert_eq!(c.tokens(), &[third, other, shared]);
            "[1] [2] [3]"
        } else {
            assert_eq!(c.tokens(), &[other, shared]);
            "[1] [2]"
        };
        let visible = c.prompt_text();
        let (_, next) = send_ready(&mut c);
        assert_eq!(next[0].params["text"], visible);
        assert_eq!(next[0].params["text"], expected, "returns before Retry={returns}");
    }
}

#[test]
fn r8_multiple_refusals_share_returned_chips_without_owning_their_order() {
    use super::{Draft, Restoring, Saved};

    let mut c = ready();
    for query in ["@au", "@src", "@zsh"] {
        c.commit_text(None, query);
        c.press(&key("enter"));
    }
    let [a, b, c] = c.tokens().to_vec().try_into().unwrap();
    let restore = |draft: &mut Draft, batch, text: &str, tokens| {
        draft.prepend(Restoring {
            batch,
            saved: Saved { text: text.into(), tokens, board: Default::default() },
        });
    };
    for retry_newest_first in [false, true] {
        let mut draft = Draft::default();
        restore(&mut draft, Some(1), "\u{FFFC}", vec![b.clone()]);
        restore(&mut draft, Some(2), "\u{FFFC}\u{FFFC}", vec![b.clone(), a.clone()]);
        restore(&mut draft, None, "", vec![a.clone()]);
        restore(&mut draft, None, "", vec![b.clone(), c.clone(), a.clone()]);

        let batches = if retry_newest_first { [2, 1] } else { [1, 2] };
        for batch in batches {
            draft.consume(batch);
        }
        assert_eq!(draft.tokens, [b.clone(), c.clone(), a.clone()]);
        assert_eq!(draft.input.text(), "\u{FFFC}\u{FFFC} \u{FFFC}");
    }

    for middle in [false, true] {
        let mut draft = Draft::default();
        restore(&mut draft, Some(1), "\u{FFFC}", vec![b.clone()]);
        if middle {
            restore(&mut draft, Some(2), "older", vec![]);
        }
        restore(&mut draft, Some(3), "\u{FFFC}\u{FFFC}", vec![b.clone(), a.clone()]);
        restore(&mut draft, None, "", vec![a.clone()]);
        draft.consume(3);
        assert_eq!(draft.tokens, [a.clone(), b.clone()]);
        let expected = if middle { "\u{FFFC} older \u{FFFC}" } else { "\u{FFFC} \u{FFFC}" };
        assert_eq!(draft.input.text(), expected);
        draft.consume(2);
        draft.consume(1);
        assert_eq!(draft.tokens, std::slice::from_ref(&a));
        assert_eq!(draft.input.text(), "\u{FFFC}");
    }
}

#[test]
fn r8_retry_keeps_authored_adjacent_chips_and_whitespace() {
    for suffix in ["", "  next"] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "first @au");
        c.press(&key("enter"));
        c.commit_text(None, "@src");
        c.press(&key("enter"));
        let original = c.tokens().to_vec();
        let (ticket, calls) = send_ready(&mut c);
        c.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery":"typed"})));
        c.press(&key("up"));
        c.input.select(0.."first ".len());
        c.press(&key("backspace"));
        c.press(&key("end"));
        c.commit_text(None, suffix);
        c.land(ticket, calls[1].kind.clone(), Err(Fault::Unsent));

        let (ticket, probe) = c.retry().unwrap();
        let calls = c.land(ticket, probe[0].kind.clone(), Ok(json!({"promptEpoch":"ok"})));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].params["target"], "obj_shell");
        assert_eq!(calls[0].params["text"], "first [1][2]");
        deliver(&mut c, ticket, &calls);
        assert_eq!(c.tokens(), original);
        assert_eq!(c.text(), format!("\u{FFFC}\u{FFFC}{suffix}"));
        let (_, next) = send_ready(&mut c);
        assert_eq!(next[0].params["text"], format!("[1][2]{suffix}"));
    }
}

#[test]
fn r9_one_return_does_not_split_an_edited_word() {
    r9_edited_word("abcdefghij");
}

#[test]
fn r9_return_after_a_short_edit_keeps_the_draft() {
    r9_edited_word("ab");
}

#[test]
fn r9_multibyte_edit_across_a_hidden_join_keeps_the_word() {
    r9_edited_word("é界🦀mot");
}

fn r9_edited_word(word: &str) {
    let mut c = ready();
    c.set_targets(&["obj_omp", "obj_shell"]);
    c.commit_text(None, "first @au");
    c.press(&key("enter"));
    let (ticket, calls) = send_ready(&mut c);
    let ids = [chip_id(&calls[0])];
    c.land(ticket, calls[0].kind.clone(), Ok(json!({"delivery":"typed"})));
    c.press(&key("up"));
    c.input.select(0.."first ".len());
    c.press(&key("backspace"));
    c.land(ticket, calls[1].kind.clone(), Err(Fault::Unsent));
    assert_eq!(c.prompt_text(), "first [1]");
    c.press(&key("end"));
    c.commit_text(None, word);
    let first = word.chars().next().unwrap().len_utf8();
    let start = "first ".len();
    c.input.select(start..start + super::MARK.len_utf8() + first);
    c.press(&key("backspace"));
    c.assert_metadata_invariants();
    let expected = format!("first {}", &word[first..]);
    assert_eq!(c.prompt_text(), expected);
    let viewer = c.viewer().to_owned();
    assert!(c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
    c.assert_metadata_invariants();
    let visible = c.prompt_text();
    let (_, next) = send_ready(&mut c);
    assert_eq!(next[0].params["text"], visible);
    assert_eq!(visible, format!("[1] {expected}"));
}

#[test]
fn r9_remove_code_does_not_drop_an_independently_returned_note() {
    for retry_first in [true, false] {
        let (mut c, [code, note], [code_id, note_id], ticket, calls) = r9_shared_refusal();
        deliver(&mut c, ticket, &calls[..1]);
        c.land(ticket, calls[1].kind.clone(), Err(Fault::Unsent));
        r9_return(&mut c, "obj_omp", &note_id);
        r9_return(&mut c, "obj_shell", &code_id);
        assert_eq!(c.prompt_text(), "[1] [2] second");
        assert_eq!(c.tokens(), &[code, note.clone()]);
        if !retry_first {
            c.remove_mention(0);
            c.assert_metadata_invariants();
            assert_eq!(c.prompt_text(), "[1] second");
        }
        let (ticket, resend) = r9_retry(&mut c, &["obj_shell"]);
        assert_eq!(resend[0].params["text"], "[1] second");
        deliver(&mut c, ticket, &resend);
        if retry_first {
            c.remove_mention(0);
        }
        let viewer = c.viewer().to_owned();
        assert!(!c.apply_receipt("composer.returned", &viewer, "obj_omp", &[note_id]));
        assert_eq!(c.prompt_text(), "[1]", "retry_first={retry_first}");
        assert_eq!(c.tokens(), &[note]);
        c.assert_metadata_invariants();
    }
}

fn r9_shared_refusal() -> (Composer, [super::Staged; 2], [String; 2], u64, Vec<super::Call>) {
    let mut c = ready();
    c.set_targets(&["obj_shell"]);
    c.commit_text(None, "@src");
    c.press(&key("enter"));
    let code = c.tokens()[0].clone();
    let (ticket, calls) = send_ready(&mut c);
    let code_id = chip_id(&calls[0]);
    deliver(&mut c, ticket, &calls);
    c.set_targets(&["obj_omp"]);
    c.commit_text(None, "@au");
    c.press(&key("enter"));
    let note = c.tokens()[0].clone();
    let (ticket, calls) = send_ready(&mut c);
    let note_id = chip_id(&calls[0]);
    deliver(&mut c, ticket, &calls);
    c.press(&key("up"));
    c.commit_text(None, " second");
    c.set_targets(&["obj_omp", "obj_shell"]);
    let (ticket, calls) = send_ready(&mut c);
    (c, [code, note], [code_id, note_id], ticket, calls)
}

fn r9_return(c: &mut Composer, terminal: &str, id: &str) {
    let viewer = c.viewer().to_owned();
    assert!(c.apply_receipt("composer.returned", &viewer, terminal, &[id.into()]));
    c.assert_metadata_invariants();
}

fn r9_retry(c: &mut Composer, expected: &[&str]) -> (u64, Vec<super::Call>) {
    let (ticket, probes) = c.retry().unwrap();
    c.assert_metadata_invariants();
    let calls = c.land(ticket, probes[0].kind.clone(), Ok(json!({"promptEpoch":"ok"})));
    c.assert_metadata_invariants();
    let mut actual: Vec<_> = calls.iter().map(|call| call.params["target"].as_str().unwrap()).collect();
    actual.sort_unstable();
    assert_eq!(actual, expected);
    (ticket, calls)
}

#[test]
fn r9_editing_only_a_join_preserves_both_chips_through_retry() {
    for paste in [None, Some("界🦀")] {
        let (mut c, chips, [code_id, note_id], ticket, calls) = r9_shared_refusal();
        deliver(&mut c, ticket, &calls[..1]);
        c.land(ticket, calls[1].kind.clone(), Err(Fault::Unsent));
        r9_return(&mut c, "obj_omp", &note_id);
        r9_return(&mut c, "obj_shell", &code_id);
        let join = super::MARK.len_utf8();
        c.input.select(join..join + 1);
        c.press(&key("backspace"));
        c.assert_metadata_invariants();
        assert_eq!(c.prompt_text(), "[1][2] second");
        if let Some(text) = paste {
            let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
            assert!(c.paste_landed(id, Some(Pasted::new(text.into()))));
            c.assert_metadata_invariants();
        }
        let (ticket, calls) = r9_retry(&mut c, &["obj_shell"]);
        deliver(&mut c, ticket, &calls);
        c.assert_metadata_invariants();
        assert_eq!(c.tokens(), &chips);
        assert_eq!(c.prompt_text(), format!("[1][2]{}", paste.unwrap_or_default()));
    }
}

#[test]
fn r9_adjacent_chips_can_be_removed_in_either_order() {
    for first in [0, 1] {
        let (mut c, chips, [code_id, note_id], ticket, calls) = r9_shared_refusal();
        deliver(&mut c, ticket, &calls[..1]);
        c.land(ticket, calls[1].kind.clone(), Err(Fault::Unsent));
        r9_return(&mut c, "obj_omp", &note_id);
        r9_return(&mut c, "obj_shell", &code_id);
        c.remove_mention(first);
        c.assert_metadata_invariants();
        assert_eq!(c.tokens(), &chips[1 - first..2 - first]);
        c.remove_mention(0);
        c.assert_metadata_invariants();
        let (ticket, calls) = r9_retry(&mut c, &["obj_shell"]);
        deliver(&mut c, ticket, &calls);
        c.assert_metadata_invariants();
        assert!(c.tokens().is_empty());
    }
}

#[test]
fn r9_deleting_adjacent_text_does_not_erase_an_independent_return() {
    for return_first in [false, true] {
        let (mut c, [_, note], [_, note_id], ticket, calls) = r9_shared_refusal();
        deliver(&mut c, ticket, &calls[..1]);
        if return_first {
            r9_return(&mut c, "obj_omp", &note_id);
        }
        c.land(ticket, calls[1].kind.clone(), Err(Fault::Unsent));
        if !return_first {
            r9_return(&mut c, "obj_omp", &note_id);
        }
        c.press(&key(if return_first { "end" } else { "home" }));
        c.commit_text(None, "界🦀");
        c.assert_metadata_invariants();
        let start = c.text().find("界🦀").unwrap();
        c.input.select(start..start + "界🦀".len());
        c.press(&key("backspace"));
        c.assert_metadata_invariants();
        let (ticket, calls) = r9_retry(&mut c, &["obj_shell"]);
        deliver(&mut c, ticket, &calls);
        c.assert_metadata_invariants();
        assert_eq!(c.tokens(), &[note], "return_first={return_first}");
        assert_eq!(c.prompt_text(), "[1]");
    }
}

#[test]
fn r9_metadata_and_retry_state_machine() {
    use std::collections::{BTreeSet, HashSet};

    const TARGETS: [&str; 2] = ["obj_omp", "obj_shell"];
    const TEXT: [&str; 5] = ["a", "é", "界", "🦀", " two\nlines"];
    let mut rng = 0x93c4_79b2_1f20_097d_u64;
    let mut pick = |n: usize| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng % n as u64) as usize
    };
    let mut retries = 0;
    let mut early_returns = 0;
    for sequence in 0..256 {
        let (mut c, [code, note], [code_id, note_id], mut ticket, calls) = r9_shared_refusal();
        let mut pending: Vec<_> = calls.into_iter().zip([false, true]).collect();
        let mut returns = vec![(1, code.id, code_id), (0, note.id, note_id)];
        let mut owned = HashSet::new();
        let mut refused = BTreeSet::new();
        for step in 0..48 {
            let action = pick(13);
            match action {
                0 | 1 if !pending.is_empty() => {
                    let pos = pick(pending.len());
                    let (call, refuse) = pending.swap_remove(pos);
                    let result = if refuse {
                        let target = TARGETS.iter().copied().find(|id| call.params["target"] == *id).unwrap();
                        refused.insert(target);
                        Err(Fault::Unsent)
                    } else {
                        Ok(json!({"delivery":"typed"}))
                    };
                    assert!(c.land(ticket, call.kind, result).is_empty());
                }
                2 if !returns.is_empty() => {
                    early_returns += usize::from(!pending.is_empty());
                    let pos = pick(returns.len());
                    let (terminal, chip, wire) = returns.swap_remove(pos);
                    r9_return(&mut c, TARGETS[terminal], &wire);
                    owned.insert(chip);
                }
                3 if pending.is_empty() && !refused.is_empty() => {
                    retries += 1;
                    let expected: Vec<_> = std::mem::take(&mut refused).into_iter().collect();
                    let (next, calls) = r9_retry(&mut c, &expected);
                    ticket = next;
                    pending.extend(calls.into_iter().map(|call| (call, pick(3) == 0)));
                }
                4 if pending.is_empty() => {
                    let targets = match pick(3) {
                        0 => &TARGETS[..1],
                        1 => &TARGETS[1..],
                        _ => &TARGETS[..],
                    };
                    c.set_targets(targets);
                    c.assert_metadata_invariants();
                    if let Ok((next, epoch)) = c.begin() {
                        owned.clear(); // An ordinary send transfers the live draft on purpose.
                        refused.clear();
                        c.assert_metadata_invariants();
                        let calls = c.land(next, epoch[0].kind.clone(), Ok(json!({"promptEpoch":"ok"})));
                        ticket = next;
                        pending.extend(calls.into_iter().map(|call| (call, pick(2) == 0)));
                    }
                }
                5 if !c.tokens().is_empty() => {
                    let index = pick(c.tokens().len());
                    if c.recall.is_none() {
                        owned.remove(&c.tokens()[index].id);
                    }
                    c.remove_mention(index);
                }
                6 => { c.press(&key("up")); }
                7 => { c.press(&key("down")); }
                8..=11 => {
                    let mut boundaries: Vec<_> = c.text().char_indices().map(|(at, _)| at).collect();
                    boundaries.push(c.text().len());
                    let a = boundaries[pick(boundaries.len())];
                    let b = if action == 8 { a } else { boundaries[pick(boundaries.len())] };
                    let range = a.min(b)..a.max(b);
                    if c.recall.is_none() {
                        for ((at, _), token) in c.text().match_indices(super::MARK).zip(c.tokens()) {
                            if range.contains(&at) {
                                owned.remove(&token.id);
                            }
                        }
                    }
                    c.input.select(range.clone());
                    if action == 9 {
                        c.commit_text(None, "");
                    } else if action == 10 {
                        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
                        c.assert_metadata_invariants();
                        assert!(c.paste_landed(id, Some(Pasted::new(TEXT[pick(TEXT.len())].into()))));
                    } else {
                        c.commit_text(None, TEXT[pick(TEXT.len())]);
                    }
                }
                12 if !c.tokens().iter().any(|chip| chip.mention.tile() == "obj_shell") => {
                    c.press(&key("end"));
                    c.commit_text(None, " @zsh");
                    c.assert_metadata_invariants();
                    c.press(&key("enter"));
                }
                _ => {}
            }
            c.assert_metadata_invariants();
            let live = c.live.as_ref().map_or(c.tokens(), |live| &live.tokens);
            for id in &owned {
                assert!(
                    live.iter().chain(c.deferred.iter().flat_map(|r| &r.saved.tokens)).any(|chip| chip.id == *id),
                    "lost {id} in sequence {sequence}, step {step}, action {action}: {:?}",
                    c.text(),
                );
            }
        }
    }
    assert!(retries >= 200 && early_returns >= 100);
}

#[test]
fn r10_whole_draft_replacement_and_single_chip_removal_differ_on_retry() {
    for (refuse_first, replace) in [(false, true), (true, true), (true, false)] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "left @au");
        c.press(&key("enter"));
        c.commit_text(None, " right");
        let (t, calls) = send_ready(&mut c);
        deliver(&mut c, t, &calls[..1]);
        c.press(&key("up"));
        c.commit_text(None, " @src");
        c.press(&key("enter"));
        assert_eq!(c.prompt_text(), "left [1] right [2]");
        if refuse_first {
            c.land(t, calls[1].kind.clone(), Err(Fault::Unsent));
            assert_eq!(c.prompt_text(), "left [1] right left right [2]");
        }
        if replace {
            let start = c.text().rfind("left").unwrap();
            c.input.select(start..c.text().len());
            c.commit_text(None, "replacement");
        } else {
            c.remove_mention(1);
        }
        if !refuse_first {
            c.land(t, calls[1].kind.clone(), Err(Fault::Unsent));
        }
        let suffix = if replace { "replacement" } else { "left right" };
        assert_eq!(c.prompt_text(), format!("left [1] right {suffix}"));
        let (t, resend) = r9_retry(&mut c, &["obj_shell"]);
        assert_eq!(resend[0].params["text"], "left [1] right");
        deliver(&mut c, t, &resend);
        let (_, next) = send_ready(&mut c);
        if replace {
            assert_eq!(next[0].params["text"], "replacement", "refuse_first={refuse_first}");
            assert!(next[0].params.get("staged").is_none());
        } else {
            assert_eq!(next[0].params["text"], "left [1] right");
            assert_eq!(next[0].params["staged"][0]["target"]["object"], "obj_note");
        }
    }
}

#[test]
fn r10_unrelated_return_leaves_text_at_a_hidden_join_as_typed() {
    for (edit, expected) in [
        (None, "[1] first [2] endabcd"),
        (Some((0, "a")), "[1] first [2] endabcd"),
        (Some((0, "")), "[1] first [2] endbcd"),
        (Some((1, "")), "[1] first [2] enbcd"),
    ] {
        let mut c = ready();
        c.commit_text(None, "@src");
        c.press(&key("enter"));
        let (t, code) = send_ready(&mut c);
        let id = chip_id(&code[0]);
        deliver(&mut c, t, &code);
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "first @au");
        c.press(&key("enter"));
        c.commit_text(None, " end");
        let (t, calls) = send_ready(&mut c);
        deliver(&mut c, t, &calls[..1]);
        c.press(&key("up"));
        c.input.select(0.."first ".len());
        c.press(&key("backspace"));
        c.input.select(super::MARK.len_utf8()..c.text().len());
        c.press(&key("backspace"));
        assert_eq!(c.prompt_text(), "[1]");
        c.land(t, calls[1].kind.clone(), Err(Fault::Unsent));
        assert_eq!(c.prompt_text(), "first [1] end");
        c.press(&key("end"));
        c.commit_text(None, if edit.is_some() { "xbcd" } else { "abcd" });
        if let Some((left, replacement)) = edit {
            let at = c.text().find("xbcd").unwrap();
            c.input.select(at - left..at + 1);
            if replacement.is_empty() {
                c.press(&key("backspace"));
            } else {
                c.commit_text(None, replacement);
            }
        }
        r9_return(&mut c, "obj_omp", &id);
        let (_, next) = send_ready(&mut c);
        assert_eq!(next[0].params["text"], expected, "{edit:?}");
    }
}

#[test]
fn r11_click_one_authored_chip_does_not_discard_another() {
    for (refuse_first, trailing) in [
        (false, " "),
        (true, " "),
        (false, ""),
        (true, ""),
    ] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "@au");
        c.press(&key("enter"));
        let (t, calls) = send_ready(&mut c);
        deliver(&mut c, t, &calls[..1]);
        c.press(&key("up"));
        c.commit_text(None, "@src");
        c.press(&key("enter"));
        if !trailing.is_empty() {
            c.commit_text(None, trailing);
        }
        assert_eq!(c.tokens()[1].mention.tile(), "obj_code");
        if refuse_first {
            c.land(t, calls[1].kind.clone(), Err(Fault::Unsent));
            c.assert_metadata_invariants();
        }
        assert_eq!(c.tokens()[1].mention.tile(), "obj_code");
        c.remove_mention(1);
        c.assert_metadata_invariants();
        if !refuse_first {
            c.land(t, calls[1].kind.clone(), Err(Fault::Unsent));
            c.assert_metadata_invariants();
        }
        let (t, resend) = r9_retry(&mut c, &["obj_shell"]);
        assert_eq!(resend[0].params["text"], "[1]");
        deliver(&mut c, t, &resend);
        c.assert_metadata_invariants();
        assert_eq!(c.prompt_text(), "[1]", "refuse_first={refuse_first}, trailing={trailing:?}");
        let (_, next) = send_ready(&mut c);
        assert_eq!(next[0].params["staged"][0]["target"]["object"], "obj_note");
    }
}

#[test]
fn r11_click_one_authored_chip_during_waiting_paste_keeps_another() {
    for pasted in [None, Some(" hi")] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "@au");
        c.press(&key("enter"));
        let (t, calls) = send_ready(&mut c);
        deliver(&mut c, t, &calls[..1]);
        c.press(&key("up"));
        c.commit_text(None, "@src");
        c.press(&key("enter"));
        c.commit_text(None, " ");
        c.land(t, calls[1].kind.clone(), Err(Fault::Unsent));
        c.assert_metadata_invariants();
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
        c.remove_mention(1);
        c.assert_metadata_invariants();
        c.paste_landed(id, pasted.map(|s| Pasted::new(s.into())));
        c.assert_metadata_invariants();
        let (t, resend) = r9_retry(&mut c, &["obj_shell"]);
        assert_eq!(resend[0].params["text"], "[1]");
        deliver(&mut c, t, &resend);
        c.assert_metadata_invariants();
        let (_, next) = send_ready(&mut c);
        assert_eq!(next[0].params["staged"][0]["target"]["object"], "obj_note", "pasted={pasted:?}");
    }
}

#[test]
fn r11_replacing_whole_suffix_including_space_drops_its_authored_chip() {
    for (refuse_first, replacement) in [
        (true, Some(" replacement")),
        (true, None),
        (false, Some("replacement")),
    ] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "left @au");
        c.press(&key("enter"));
        c.commit_text(None, " right");
        let (t, calls) = send_ready(&mut c);
        deliver(&mut c, t, &calls[..1]);
        c.press(&key("up"));
        c.commit_text(None, " @src");
        c.press(&key("enter"));
        if refuse_first {
            c.land(t, calls[1].kind.clone(), Err(Fault::Unsent));
            c.assert_metadata_invariants();
            assert_eq!(c.prompt_text(), "left [1] right left right [2]");
            let start = c.text().rfind(" left").unwrap();
            c.input.select(start..c.text().len());
        } else {
            c.input.select(0..c.text().len());
        }
        match replacement {
            Some(text) => {
                c.commit_text(None, text);
            }
            None => {
                c.press(&key("backspace"));
            }
        }
        c.assert_metadata_invariants();
        if !refuse_first {
            c.land(t, calls[1].kind.clone(), Err(Fault::Unsent));
            c.assert_metadata_invariants();
        }
        let (t, resend) = r9_retry(&mut c, &["obj_shell"]);
        assert_eq!(resend[0].params["text"], "left [1] right");
        deliver(&mut c, t, &resend);
        c.assert_metadata_invariants();
        match replacement {
            Some(_) => {
                let (_, next) = send_ready(&mut c);
                assert_eq!(
                    next[0].params["text"].as_str().unwrap().trim(),
                    "replacement",
                    "refuse_first={refuse_first}, staged={}",
                    next[0].params["staged"]
                );
                assert!(next[0].params.get("staged").is_none());
            }
            None => {
                assert_eq!(c.prompt_text(), "");
                assert!(c.tokens().is_empty());
            }
        }
    }
}

#[test]
fn r11_partial_selection_including_join_keeps_authored_chip() {
    for partial in [" left right", " left "] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "left @au");
        c.press(&key("enter"));
        c.commit_text(None, " right");
        let (t, calls) = send_ready(&mut c);
        deliver(&mut c, t, &calls[..1]);
        c.press(&key("up"));
        c.commit_text(None, " @src");
        c.press(&key("enter"));
        c.land(t, calls[1].kind.clone(), Err(Fault::Unsent));
        assert_eq!(c.prompt_text(), "left [1] right left right [2]");
        let start = c.text().rfind(" left").unwrap();
        c.input.select(start..start + partial.len());
        c.commit_text(None, " new ");
        c.assert_metadata_invariants();
        let (t, resend) = r9_retry(&mut c, &["obj_shell"]);
        assert_eq!(resend[0].params["text"], "left [1] right");
        deliver(&mut c, t, &resend);
        c.assert_metadata_invariants();
        let (_, next) = send_ready(&mut c);
        let staged: Vec<_> = next[0].params["staged"]
            .as_array()
            .expect("staged mentions")
            .iter()
            .map(|m| m["target"]["object"].as_str().unwrap())
            .collect();
        assert_eq!(staged, vec!["obj_note", "obj_code"], "partial={partial:?}");
    }
}

#[test]
fn r11_replacing_whole_suffix_including_join_keeps_receipt_returned_chip() {
    let mut c = ready();
    c.set_targets(&["obj_omp", "obj_shell"]);
    c.commit_text(None, "left @au");
    c.press(&key("enter"));
    c.commit_text(None, " right");
    let (t, calls) = send_ready(&mut c);
    let note_id = chip_id(&calls[0]);
    deliver(&mut c, t, &calls[..1]);
    c.press(&key("up"));
    c.commit_text(None, " @src");
    c.press(&key("enter"));
    c.land(t, calls[1].kind.clone(), Err(Fault::Unsent));
    r9_return(&mut c, "obj_omp", &note_id);
    let start = c.text().rfind(" left").unwrap();
    c.input.select(start..c.text().len());
    c.commit_text(None, " replacement");
    c.assert_metadata_invariants();
    let (t, resend) = r9_retry(&mut c, &["obj_shell"]);
    assert_eq!(resend[0].params["text"], "left [1] right");
    deliver(&mut c, t, &resend);
    c.assert_metadata_invariants();
    let (_, next) = send_ready(&mut c);
    let staged = next[0].params["staged"].as_array().expect("receipt note stays staged");
    assert_eq!(staged.len(), 1);
    assert_eq!(staged[0]["target"]["object"], "obj_note");
}

#[test]
fn r12_later_click_must_not_change_an_earlier_replayed_selection() {
    for click in [false, true] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "@au");
        c.press(&key("enter"));
        let (t, sent) = send_ready(&mut c);
        deliver(&mut c, t, &sent[..1]);
        c.press(&key("up"));
        c.commit_text(None, "@src");
        c.press(&key("enter"));
        c.land(t, sent[1].kind.clone(), Err(Fault::Unsent));
        assert_eq!(c.prompt_text(), "[1] [2]");
        for k in ["end", "left", "shift-left"] {
            c.press(&key(k));
        }
        assert_eq!(c.input.selected(), " ");
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else {
            panic!("paste");
        };
        c.press(&key("right"));
        c.press(&key("shift-end"));
        c.commit_text(None, "new");
        assert_eq!(c.prompt_text(), "[1][2]new");
        if click {
            c.remove_mention(1);
        }
        c.paste_landed(id, None);
        c.assert_metadata_invariants();
        assert_eq!(c.prompt_text(), "[1] new");
        let (t, resend) = r9_retry(&mut c, &["obj_shell"]);
        assert_eq!(resend[0].params["text"], "[1]");
        deliver(&mut c, t, &resend);
        let (_, next) = send_ready(&mut c);
        assert_eq!(
            next[0].params["text"], "new", "click={click}, staged={}", next[0].params["staged"]
        );
        assert!(next[0].params.get("staged").is_none());
    }
}

#[test]
fn r12_empty_refusal_does_not_shield_the_deleted_authored_suffix() {
    let mut c = ready();
    c.set_targets(&["obj_omp", "obj_shell"]);
    c.commit_text(None, "@au");
    c.press(&key("enter"));
    let note = c.tokens()[0].clone();
    let h = host("desk");
    for suffix in ["@src", ""] {
        let (ticket, calls) = send_ready(&mut c);
        deliver(&mut c, ticket, &calls[..1]);
        c.land(ticket, calls[1].kind.clone(), Err(Fault::Lost));
        c.park(ticket, h.clone(), 1);
        c.press(&key("up"));
        if !suffix.is_empty() {
            c.commit_text(None, suffix);
            c.press(&key("enter"));
        }
    }

    c.remove_mention(0);
    c.press(&key("end"));
    c.commit_text(None, "tail @zsh");
    c.press(&key("enter"));
    for _ in 0..2 {
        let (ticket, checks) = c.take_resume(&h, 2).unwrap();
        c.land(
            ticket,
            checks[0].kind.clone(),
            Ok(json!({"delivery":"not-delivered"})),
        );
    }
    assert_eq!(c.prompt_text(), "[1][2] tail [3]");

    let end = 2 * super::MARK.len_utf8();
    c.input.select(end..end + 1);
    c.press(&key("backspace"));
    c.input.select(end..c.text().len());
    c.commit_text(None, "replacement");

    let (ticket, calls) = r9_retry(&mut c, &["obj_shell"]);
    assert_eq!(calls[0].params["text"], "[1][2]");
    deliver(&mut c, ticket, &calls);
    c.assert_metadata_invariants();
    let (_, next) = send_ready(&mut c);
    let objects: Vec<_> = next[0].params["staged"].as_array().unwrap()
        .iter().map(|m| &m["target"]["object"]).collect();
    assert_eq!(objects, vec![&note.mention.target["object"]], "text={}", next[0].params["text"]);
}

#[test]
fn r12_later_chip_click_does_not_reclassify_an_earlier_selection_on_replay() {
    for delayed in [false, true] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "@au");
        c.press(&key("enter"));
        let (ticket, calls) = send_ready(&mut c);
        deliver(&mut c, ticket, &calls[..1]);
        c.press(&key("up"));
        c.commit_text(None, "@src");
        c.press(&key("enter"));
        c.land(ticket, calls[1].kind.clone(), Err(Fault::Unsent));
        assert_eq!(c.prompt_text(), "[1] [2]");

        c.press(&key("home"));
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else {
            panic!("paste");
        };
        if !delayed {
            c.paste_landed(id, Some(Pasted::new("x".into())));
        }
        for k in ["home", "right", "right", "right", "shift-right", "delete"] {
            c.press(&key(k));
        }
        if delayed {
            assert_eq!(c.tokens()[1].mention.tile(), "obj_code");
            c.remove_mention(1);
            c.paste_landed(id, Some(Pasted::new("x".into())));
        }

        let (ticket, retry) = r9_retry(&mut c, &["obj_shell"]);
        assert_eq!(retry[0].params["text"], "[1]");
        deliver(&mut c, ticket, &retry);
        let (_, next) = send_ready(&mut c);
        assert_eq!(next[0].params["text"], "x", "delayed={delayed}");
        assert!(next[0].params.get("staged").is_none(), "delayed={delayed}");
    }
}

#[test]
fn r12_split_chip_click_paste_keeps_the_other_authored_chip() {
    split_click(false);
}

#[test]
fn r12_split_chip_click_cut_keeps_the_other_authored_chip() {
    split_click(true);
}

fn split_click(cut: bool) {
    let mut c = ready();
    c.commit_text(None, "@src");
    c.press(&key("enter"));
    let (ticket, calls) = send_ready(&mut c);
    let code_id = chip_id(&calls[0]);
    deliver(&mut c, ticket, &calls);

    c.set_targets(&["obj_omp", "obj_shell"]);
    c.commit_text(None, "@au");
    c.press(&key("enter"));
    let note = c.tokens()[0].clone();
    let (ticket, calls) = send_ready(&mut c);
    deliver(&mut c, ticket, &calls[..1]);
    c.press(&key("up"));
    c.commit_text(None, "  ");
    c.land(ticket, calls[1].kind.clone(), Err(Fault::Unsent));
    r9_return(&mut c, "obj_omp", &code_id);
    assert_eq!(c.text(), "\u{FFFC} \u{FFFC}  ");

    for k in ["home", "right", "shift-right", "shift-right", "shift-right"] {
        c.press(&key(k));
    }
    let (id, back) = match c.press(&key(if cut { "ctrl-x" } else { "ctrl-v" })) {
        Pressed::Cut(text, id) => (id, Some(text)),
        Pressed::Paste(id) => (id, None),
        _ => panic!("clipboard edit"),
    };
    assert_eq!(c.text(), "\u{FFFC} ");
    assert_eq!(c.tokens()[0].mention.tile(), "obj_code");
    c.remove_mention(0);
    if cut {
        c.finish_clipboard(|waiting, draft, keep| {
            waiting.came(draft, id, back.map(super::Insert::from_clipboard), keep)
        });
    } else {
        c.paste_landed(id, None);
    }
    assert_eq!(c.tokens(), std::slice::from_ref(&note));

    let (ticket, retry) = r9_retry(&mut c, &["obj_shell"]);
    assert_eq!(retry[0].params["text"], "[1]");
    deliver(&mut c, ticket, &retry);
    assert_eq!(c.tokens(), std::slice::from_ref(&note), "cut={cut}");
    let (_, next) = send_ready(&mut c);
    assert_eq!(next[0].params["staged"][0]["target"]["object"], "obj_note");
}

#[test]
fn r12_paste_replay_redraws_when_the_visible_chip_identity_changes() {
    let mut c = ready();
    for query in ["@au", "@src"] {
        c.commit_text(None, query);
        c.press(&key("enter"));
    }
    assert_eq!(c.prompt_text(), "[1][2]");
    c.press(&key("home"));
    c.press(&key("shift-right"));
    let Pressed::Paste(id) = c.press(&key("ctrl-v")) else {
        panic!("paste");
    };
    c.press(&key("right"));
    c.press(&key("delete"));
    assert_eq!(c.prompt_text(), "[1]");
    assert_eq!(c.tokens()[0].mention.tile(), "obj_code");

    let redraw = c.paste_landed(id, None);
    assert_eq!(c.prompt_text(), "[1]");
    assert_eq!(c.tokens()[0].mention.tile(), "obj_note");
    assert!(redraw, "the chip row must redraw even when the field text is unchanged");
}

#[test]
fn r12_staging_a_new_mention_keeps_an_existing_authored_note() {
    for refuse_first in [false, true] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "first @au");
        c.press(&key("enter"));
        let (t, sent) = send_ready(&mut c);
        deliver(&mut c, t, &sent[..1]);
        c.press(&key("up"));
        for k in ["home", WORD_SELECT_RIGHT, "shift-right", "backspace", "end"] {
            c.press(&key(k));
        }
        assert_eq!(c.prompt_text(), "[1]");
        if refuse_first {
            c.land(t, sent[1].kind.clone(), Err(Fault::Unsent));
        }
        c.press(&key("end"));
        c.commit_text(None, "@src");
        assert!(c.picker_open());
        c.press(&key("enter"));
        if !refuse_first {
            c.land(t, sent[1].kind.clone(), Err(Fault::Unsent));
        }
        c.assert_metadata_invariants();
        let (t, resend) = r9_retry(&mut c, &["obj_shell"]);
        assert_eq!(resend[0].params["text"], "first [1]");
        deliver(&mut c, t, &resend);
        let (_, next) = send_ready(&mut c);
        let objects: Vec<_> = next[0].params["staged"].as_array().unwrap()
            .iter().map(|m| &m["target"]["object"]).collect();
        assert_eq!(
            objects, vec!["obj_note", "obj_code"],
            "refuse_first={refuse_first}, text={}", next[0].params["text"]
        );
    }
}

#[test]
fn r12_clicking_authored_chip_does_not_keep_retried_prefix() {
    for click_first in [false, true] {
        let mut c = ready();
        c.commit_text(None, "first ");
        let (t, sent) = send_ready(&mut c);
        c.land(t, sent[0].kind.clone(), Err(Fault::Unsent));
        c.press(&key("end"));
        c.commit_text(None, "@src");
        c.press(&key("enter"));
        assert_eq!(c.prompt_text(), "first [1]");
        if click_first {
            c.remove_mention(0);
        }
        let (t, resend) = r9_retry(&mut c, &["obj_omp"]);
        assert_eq!(resend[0].params["text"], "first");
        deliver(&mut c, t, &resend);
        if !click_first {
            c.remove_mention(0);
        }
        c.assert_metadata_invariants();
        let extra = if c.text().is_empty() {
            None
        } else {
            let (_, calls) = send_ready(&mut c);
            Some(calls[0].params["text"].clone())
        };
        assert_eq!(extra, None, "click_first={click_first}");
    }
}

#[test]
fn r12_clipboard_rollback_protects_restored_space_from_a_chip_click() {
    for chord in ["ctrl-v", "ctrl-x"] {
        let mut c = ready();
        c.commit_text(None, "first ");
        let (t, sent) = send_ready(&mut c);
        c.land(t, sent[0].kind.clone(), Err(Fault::Unsent));
        c.press(&key("end"));
        c.commit_text(None, "@src");
        c.press(&key("enter"));
        c.input.select(0.."first".len());
        let (id, back) = match c.press(&key(chord)) {
            Pressed::Paste(id) => (id, None),
            Pressed::Cut(text, id) => (id, Some(text)),
            _ => panic!("clipboard edit"),
        };
        assert_eq!(c.text(), " \u{FFFC}");
        c.remove_mention(0);
        if let Some(text) = back {
            c.finish_clipboard(|waiting, draft, keep| {
                waiting.came(draft, id, Some(super::Insert::from_clipboard(text)), keep)
            });
        } else {
            c.paste_landed(id, None);
        }
        assert_eq!(c.text(), "first ", "{chord}");
        let (t, resend) = r9_retry(&mut c, &["obj_omp"]);
        assert_eq!(resend[0].params["text"], "first");
        deliver(&mut c, t, &resend);
        assert!(c.text().is_empty(), "{chord}: {:?}", c.text());
    }
}

#[test]
fn r13_backspacing_one_new_character_does_not_drop_an_authored_note() {
    for early in [false, true] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "first @au");
        c.press(&key("enter"));
        let (t, sent) = send_ready(&mut c);
        deliver(&mut c, t, &sent[..1]);
        c.press(&key("up"));
        for k in ["home", WORD_SELECT_RIGHT, "shift-right", "backspace", "end"] {
            c.press(&key(k));
        }
        assert_eq!(c.prompt_text(), "[1]");
        if early { c.land(t, sent[1].kind.clone(), Err(Fault::Unsent)); }
        c.press(&key("end"));
        c.commit_text(None, "界");
        c.press(&key("backspace"));
        if !early { c.land(t, sent[1].kind.clone(), Err(Fault::Unsent)); }
        let (t, retry) = r9_retry(&mut c, &["obj_shell"]);
        assert_eq!(retry[0].params["text"], "first [1]");
        deliver(&mut c, t, &retry);
        c.assert_metadata_invariants();
        assert_eq!(c.prompt_text(), "[1]", "early={early}");
        let (_, next) = send_ready(&mut c);
        assert_eq!(next[0].params["staged"][0]["target"]["object"], "obj_note");
    }
}

#[test]
fn r13_removing_a_middle_returned_chip_does_not_duplicate_the_join() {
    let mut c = ready();
    let mut ids = Vec::new();
    for query in ["@au", "@src"] {
        c.commit_text(None, query);
        c.press(&key("enter"));
        let (t, calls) = send_ready(&mut c);
        ids.push(chip_id(&calls[0]));
        deliver(&mut c, t, &calls);
    }
    c.commit_text(None, "tail");
    r9_return(&mut c, "obj_omp", &ids[0]);
    r9_return(&mut c, "obj_omp", &ids[1]);
    assert_eq!(c.prompt_text(), "[1] [2] tail");
    assert_eq!(c.tokens()[1].mention.tile(), "obj_note");
    c.remove_mention(1);
    c.assert_metadata_invariants();
    let (_, next) = send_ready(&mut c);
    assert_eq!(next[0].params["staged"][0]["target"]["object"], "obj_code");
    assert_eq!(next[0].params["text"], "[1] tail");
}

#[test]
fn r13_empty_clipboard_reply_does_not_undo_picker_dismissal() {
    let mut c = ready();
    c.commit_text(None, "@au");
    let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
    c.press(&key("escape"));
    assert!(!c.picker_open());
    let redraw = c.paste_landed(id, None);
    let reopened = c.picker_open();
    c.press(&key("enter"));
    let (_, calls) = send_ready(&mut c);
    assert_eq!(calls[0].params["text"], "@au", "redraw={redraw}, reopened={reopened}, staged={}", calls[0].params["staged"]);
    assert!(calls[0].params.get("staged").is_none());
}

#[test]
fn r13_dismissing_an_unrelated_return_does_not_reauthorize_a_confirmed_target() {
    for refuse_before_click in [false, true] {
        let mut c = ready();
        c.commit_text(None, "@au");
        c.press(&key("enter"));
        let (t, note) = send_ready(&mut c);
        let id = chip_id(&note[0]);
        deliver(&mut c, t, &note);
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "approved");
        let (t, calls) = send_ready(&mut c);
        deliver(&mut c, t, &calls[..1]);
        if refuse_before_click { c.land(t, calls[1].kind.clone(), Err(Fault::Unsent)); }
        r9_return(&mut c, "obj_omp", &id);
        assert_eq!(c.tokens()[0].mention.tile(), "obj_note");
        c.remove_mention(0);
        if !refuse_before_click { c.land(t, calls[1].kind.clone(), Err(Fault::Unsent)); }
        assert_eq!(c.prompt_text(), "approved");
        let (_, next) = send_ready(&mut c);
        let targets: Vec<_> = next.iter().map(|call| {
            assert_eq!(call.params["text"], "approved");
            assert!(call.params.get("staged").is_none());
            call.params["target"].as_str().unwrap()
        }).collect();
        assert_eq!(targets, vec!["obj_shell"], "refuse_before_click={refuse_before_click}");
    }
}

#[test]
fn r13_delete_and_selection_replacement_keep_their_intent_during_clipboard_replay() {
    for (erase, selected) in [("delete", false), ("backspace", false), ("backspace", true)] {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        c.commit_text(None, "first @au");
        c.press(&key("enter"));
        let (t, sent) = send_ready(&mut c);
        deliver(&mut c, t, &sent[..1]);
        c.press(&key("up"));
        c.input.select(0.."first ".len());
        c.press(&key("backspace"));
        c.land(t, sent[1].kind.clone(), Err(Fault::Unsent));
        c.press(&key("end"));
        c.commit_text(None, "界");
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
        if erase == "delete" {
            c.press(&key("left"));
        } else if selected {
            c.press(&key("shift-left"));
        }
        c.press(&key(erase));
        c.paste_landed(id, None);
        let (t, retry) = r9_retry(&mut c, &["obj_shell"]);
        assert_eq!(retry[0].params["text"], "first [1]");
        deliver(&mut c, t, &retry);
        c.assert_metadata_invariants();
        assert_eq!(c.prompt_text(), if selected { "" } else { "[1]" }, "{erase}");
    }
}

#[test]
fn r13_removing_adjacent_returns_collapses_only_the_generated_joins() {
    for order in [[0, 0, 0], [1, 1, 0]] {
        let mut c = ready();
        let mut ids = Vec::new();
        for query in ["@au", "@src", "@zsh"] {
            c.commit_text(None, query);
            c.press(&key("enter"));
            let (t, calls) = send_ready(&mut c);
            ids.push(chip_id(&calls[0]));
            deliver(&mut c, t, &calls);
        }
        c.commit_text(None, "  tail");
        for id in ids {
            r9_return(&mut c, "obj_omp", &id);
        }
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
        for (index, remaining) in order.into_iter().zip([
            "\u{FFFC} \u{FFFC}   tail",
            "\u{FFFC}   tail",
            "  tail",
        ]) {
            c.remove_mention(index);
            c.assert_metadata_invariants();
            assert_eq!(c.text(), remaining, "order={order:?}");
        }
        assert!(!c.paste_landed(id, None));
        assert_eq!(c.text(), "  tail");
        c.assert_metadata_invariants();
    }
}

#[test]
fn r13_removing_the_restored_prompts_own_mention_allows_a_new_send() {
    let mut c = ready();
    c.set_targets(&["obj_omp", "obj_shell"]);
    c.commit_text(None, "approved @au");
    c.press(&key("enter"));
    let (t, sent) = send_ready(&mut c);
    deliver(&mut c, t, &sent[..1]);
    c.land(t, sent[1].kind.clone(), Err(Fault::Unsent));
    c.remove_mention(0);
    let (_, next) = send_ready(&mut c);
    let targets: Vec<_> = next.iter().map(|call| {
        assert_eq!(call.params["text"], "approved");
        assert!(call.params.get("staged").is_none());
        call.params["target"].as_str().unwrap()
    }).collect();
    assert_eq!(targets, ["obj_omp", "obj_shell"]);
}

#[test]
fn r13_clipboard_only_redraws_and_reopens_the_picker_when_the_query_changes() {
    let mut c = ready();
    c.commit_text(None, "@au");
    c.press(&key("escape"));
    for (text, changed) in [("", false), ("d", true)] {
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
        assert_eq!(c.paste_landed(id, Some(Pasted::new(text.into()))), changed);
        assert_eq!(c.picker_open(), changed);
    }
    c.press(&key("enter"));
    let (_, calls) = send_ready(&mut c);
    assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_note");
}

mod r14_probes {
    use super::*;

    fn send_chip(c: &mut Composer, query: &str) -> String {
        c.commit_text(None, query);
        c.press(&key("enter"));
        let (t, calls) = send_ready(c);
        let id = chip_id(&calls[0]);
        deliver(c, t, &calls);
        id
    }

    #[test]
    fn click_then_typing_then_return_keeps_the_typed_word_intact() {
        for (removal, replay) in [("click", false), ("click", true), ("delete", true)] {
            let mut c = ready();
            let note = send_chip(&mut c, "@au");
            let code = send_chip(&mut c, "@src");
            c.commit_text(None, "pre");
            let (t, pending) = send_ready(&mut c);
            c.commit_text(None, "tail");
            r9_return(&mut c, "obj_omp", &note);
            c.land(t, pending[0].kind.clone(), Err(Fault::Unsent));
            assert_eq!(c.prompt_text(), "pre [1] tail");
            let paste = replay.then(|| {
                let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
                id
            });
            if removal == "click" {
                c.remove_mention(0);
            } else {
                for k in ["home", "right", "right", "right", "shift-right", "shift-right", "delete"] {
                    c.press(&key(k));
                }
            }
            assert_eq!(c.text(), "pre tail");
            c.commit_text(None, "fix");
            assert_eq!(c.text(), "prefix tail");
            r9_return(&mut c, "obj_omp", &code);
            if let Some(id) = paste {
                assert!(c.paste_landed(id, None));
            }
            let (_, next) = send_ready(&mut c);
            assert_eq!(next[0].params["text"], "[1] prefix tail", "{removal}, replay={replay}");
            assert_eq!(next[0].params["staged"][0]["target"]["object"], "obj_code");
        }
    }

    #[test]
    fn metadata_only_return_during_empty_paste_keeps_the_picker_dismissed() {
        let mut c = ready();
        let id = send_chip(&mut c, "@au");
        c.press(&key("up"));
        c.commit_text(None, " @src");
        assert_eq!(c.prompt_text(), "[1] @src");
        assert!(c.picker_open());
        let Pressed::Paste(req) = c.press(&key("ctrl-v")) else { panic!("paste") };
        c.press(&key("escape"));
        assert!(!c.picker_open());
        r9_return(&mut c, "obj_omp", &id);
        let redraw = c.paste_landed(req, None);
        assert_eq!(c.prompt_text(), "[1] @src");
        let reopened = c.picker_open();
        c.press(&key("enter"));
        let (_, calls) = send_ready(&mut c);
        let staged = calls[0].params["staged"].as_array().unwrap();
        assert_eq!(calls[0].params["text"], "[1] @src", "redraw={redraw} reopened={reopened} staged={staged:?}");
        assert!(!redraw && !reopened);
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0]["target"]["object"], "obj_note");
    }

    #[test]
    fn keyboard_removal_of_only_the_unrelated_return_does_not_repeat_delivery() {
        for removal in ["backspace", "delete", "ctrl-x"] {
            for early in [false, true] {
                let mut c = ready();
                let note = send_chip(&mut c, "@au");
                c.set_targets(&["obj_omp", "obj_shell"]);
                c.commit_text(None, "approved");
                let (t, sent) = send_ready(&mut c);
                deliver(&mut c, t, &sent[..1]);
                if early {
                    c.land(t, sent[1].kind.clone(), Err(Fault::Unsent));
                }
                r9_return(&mut c, "obj_omp", &note);
                c.press(&key("home"));
                c.press(&key("shift-right"));
                c.press(&key("shift-right"));
                if let Pressed::Cut(text, id) = c.press(&key(removal)) {
                    assert_eq!(text, if early { "\u{FFFC} " } else { "\u{FFFC}" });
                    c.finish_clipboard(|waiting, draft, keep| waiting.came(draft, id, None, keep));
                }
                if !early {
                    c.land(t, sent[1].kind.clone(), Err(Fault::Unsent));
                }
                assert_eq!(c.text(), "approved");
                let (_, next) = send_ready(&mut c);
                let targets: Vec<_> = next.iter().map(|rpc| {
                    assert_eq!(rpc.params["text"], "approved");
                    assert!(rpc.params.get("staged").is_none());
                    rpc.params["target"].as_str().unwrap()
                }).collect();
                assert_eq!(targets, ["obj_shell"], "{removal}, early={early}");
            }
        }
    }
}

mod unchanged_replacements {
    use super::*;

    fn partial(text: &str) -> Composer {
        let mut c = ready();
        c.set_targets(&["obj_omp", "obj_shell"]);
        for (i, line) in text.split('\n').enumerate() {
            if i != 0 {
                c.press(&key("enter"));
            }
            c.commit_text(None, line);
        }
        let (ticket, calls) = send_ready(&mut c);
        deliver(&mut c, ticket, &calls[..1]);
        c.land(ticket, calls[1].kind.clone(), Err(Fault::Unsent));
        c.press(&key("end"));
        assert_eq!(c.text(), text);
        c
    }

    fn start_paste(c: &mut Composer) -> u64 {
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
        id
    }

    fn assert_send_targets(c: &mut Composer, text: &str, expected: &[&str]) {
        let (_, calls) = send_ready(c);
        let targets: Vec<_> = calls.iter().map(|call| {
            assert_eq!(call.params["text"], text);
            call.params["target"].as_str().unwrap()
        }).collect();
        assert_eq!(targets, expected);
    }

    #[test]
    fn same_platform_replacement_or_paste_preserves_send_scope_and_retry_cleanup() {
        for replace in ["range", "selection", "paste"] {
            for retry in [false, true] {
                let mut c = partial("approved");
                match replace {
                    "range" => assert!(!c.commit_text(Some(7..8), "d")),
                    "selection" => {
                        c.press(&key("shift-left"));
                        assert!(c.commit_text(None, "d"));
                    }
                    "paste" => {
                        c.press(&key("shift-left"));
                        let id = start_paste(&mut c);
                        assert!(c.paste_landed(id, Some(Pasted::new("d".into()))));
                    }
                    _ => unreachable!(),
                }
                assert_eq!(c.input.selection(), 8..8);
                if retry {
                    let (ticket, calls) = r9_retry(&mut c, &["obj_shell"]);
                    assert_eq!(calls[0].params["text"], "approved");
                    deliver(&mut c, ticket, &calls);
                    assert_eq!(c.text(), "", "{replace}");
                } else {
                    assert_send_targets(&mut c, "approved", &["obj_shell"]);
                }
            }
        }
    }

    #[test]
    fn real_byte_change_authorizes_a_new_send() {
        let mut c = partial("approved");
        assert!(c.commit_text(Some(7..8), "s"));
        assert_send_targets(&mut c, "approves", &["obj_omp", "obj_shell"]);
    }

    #[test]
    fn utf16_ranges_and_boundary_no_ops_preserve_restored_utf8() {
        let mut c = partial("界é🦀");
        assert!(!c.commit_text(Some(0..4), "界é🦀"));
        for chord in ["delete", "ctrl-x", "ctrl-z", "ctrl-shift-z", "home", "backspace"] {
            assert!(matches!(c.press(&key(chord)), Pressed::Handled), "{chord}");
        }
        assert_eq!(c.input.selection(), 0..0);
        assert!(!c.commit_text(Some(4..4), ""));
        assert_eq!(c.input.selection(), 0..0);
        assert_send_targets(&mut c, "界é🦀", &["obj_shell"]);
    }

    #[test]
    fn ime_overlay_can_cancel_or_land_identical_text_without_reauthorizing() {
        for (mark, explicit, finish) in [
            ("仮", true, "range"),
            ("仮", true, "commit"),
            ("仮", false, "commit"),
            ("🦀", true, "accept"),
            ("仮", true, "cancel"),
            ("仮", false, "empty mark"),
            ("仮", false, "empty commit"),
        ] {
            let mut c = partial("界é🦀");
            c.press(&key("shift-left"));
            assert!(c.compose(explicit.then_some(2..4), mark, Some(0..0)));
            assert_eq!(c.composition().selected(c.input()), Some(2..2));
            assert_eq!(c.composition().range(c.input()), Some(2..2 + mark.encode_utf16().count()));
            assert_eq!(c.visible(), format!("界é{mark}"));
            assert!(match finish {
                "range" => c.commit_text(Some(2..3), "🦀"),
                "commit" => c.commit_text(None, "🦀"),
                "accept" => c.uncompose(true),
                "cancel" => c.uncompose(false),
                "empty mark" => c.compose(None, "", None),
                "empty commit" => c.commit_text(None, ""),
                _ => unreachable!(),
            });
            assert_eq!(c.composition().range(c.input()), None);
            let selected = matches!(finish, "cancel" | "empty mark" | "empty commit");
            assert_eq!(c.input.selection(), if selected { 5..9 } else { 9..9 }, "{finish}");
            assert_send_targets(&mut c, "界é🦀", &["obj_shell"]);
        }
    }

    #[test]
    fn keyboard_insertion_over_an_identical_selection_keeps_retry_scope() {
        let mut c = partial("ap\nproved");
        c.press(&key("home"));
        c.press(&key("shift-left"));
        assert_eq!(c.input.selected(), "\n");
        c.press(&key("enter"));
        assert_eq!(c.input.selection(), 3..3);
        assert_send_targets(&mut c, "ap\nproved", &["obj_shell"]);
    }

    #[test]
    fn unchanged_replacement_keeps_chip_identity_and_picker_dismissal() {
        for replace in ["plain", "chip", "span", "paste", "paste span", "empty paste", "ime", "cancel"] {
            let mut c = ready();
            c.commit_text(None, "@au");
            c.press(&key("enter"));
            let id = c.tokens()[0].id.clone();
            c.commit_text(None, " @src");
            c.press(&key(if replace == "paste span" { "ctrl-a" } else { "shift-left" }));
            assert!(c.picker_open());
            c.press(&key("escape"));
            match replace {
                "plain" => assert!(c.commit_text(None, "c")),
                "chip" => assert!(c.commit_text(Some(0..1), "\u{FFFC}")),
                "span" => assert!(c.commit_text(Some(0..6), "\u{FFFC} @src")),
                "paste" | "paste span" => {
                    let req = start_paste(&mut c);
                    let text = if replace == "paste" { "c" } else { "\u{FFFC} @src" };
                    assert!(c.paste_landed(req, Some(Pasted::new(text.into()))));
                }
                "empty paste" => {
                    let req = start_paste(&mut c);
                    assert!(c.paste_landed(req, Some(Pasted::new(String::new()))));
                    assert_eq!(c.input.selected(), "c");
                }
                "ime" | "cancel" => {
                    assert!(c.compose(Some(0..6), "仮", None));
                    if replace == "ime" {
                        assert!(c.commit_text(Some(0..1), "\u{FFFC} @src"));
                    } else {
                        assert!(c.uncompose(false));
                    }
                }
                _ => unreachable!(),
            }
            assert!(!c.picker_open(), "{replace}");
            assert_eq!(c.tokens()[0].id, id);
            assert_eq!(c.prompt_text(), "[1] @src");
            let (_, calls) = send_ready(&mut c);
            assert_eq!(calls[0].params["text"], "[1] @src");
            assert_eq!(calls[0].params["staged"].as_array().unwrap().len(), 1);
        }
    }

    #[test]
    fn real_replacement_spanning_a_chip_removes_it_and_scrubs_raw_markers() {
        let mut c = ready();
        c.commit_text(None, "@au");
        c.press(&key("enter"));
        c.commit_text(None, " tail");
        assert!(c.commit_text(Some(0..6), "\u{FFFC} plain"));
        let (_, calls) = send_ready(&mut c);
        assert_eq!(calls[0].params["text"], "plain");
        assert!(calls[0].params.get("staged").is_none());
    }

    #[test]
    fn a_whole_field_replacement_waits_if_earlier_paste_can_change_ownership() {
        for later_paste in [false, true] {
            for first in ["d", "s"] {
                let mut c = partial("approved");
                c.press(&key("shift-left"));
                let earlier = start_paste(&mut c);
                c.press(&key("ctrl-a"));
                if later_paste {
                    let later = start_paste(&mut c);
                    assert!(c.paste_landed(later, Some(Pasted::new("approved".into()))));
                } else {
                    assert!(c.commit_text(None, "approved"));
                }
                c.paste_landed(earlier, Some(Pasted::new(first.into())));
                let expected: &[_] = if first == "d" { &["obj_shell"] } else { &["obj_omp", "obj_shell"] };
                assert_send_targets(&mut c, "approved", expected);
            }
        }
    }
}

mod r17_checks {
    use super::*;

    fn paste(c: &mut Composer) -> u64 {
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("expected paste") };
        id
    }

    fn copy_all(c: &mut Composer) -> String {
        c.press(&key("ctrl-a"));
        let Pressed::Copy(text) = c.press(&key("ctrl-c")) else { panic!("expected copy") };
        text
    }

    fn cut(c: &mut Composer, expected: &str) {
        let Pressed::Cut(text, id) = c.press(&key("ctrl-x")) else { panic!("expected cut") };
        assert_eq!(text, expected);
        c.finish_clipboard(|w, d, keep| w.came(d, id, None, keep));
    }

    fn stage(c: &mut Composer, queries: &[&str]) {
        for query in queries {
            c.commit_text(None, query);
            c.press(&key("enter"));
        }
    }

    #[test]
    fn cut_takes_the_copied_byte_when_an_identical_paste_replays_without_the_chip() {
        for (plain, expected) in [("abcdef", "bcdef"), ("a🦀b", "🦀b")] {
            for delayed in [false, true] {
                let mut c = ready();
                stage(&mut c, &["@au"]);
                c.commit_text(None, plain);
                let copied = copy_all(&mut c);
                c.press(&key("home"));
                let first = paste(&mut c);
                if !delayed {
                    c.paste_landed(first, Some(Pasted::new(copied.clone())));
                }
                c.press(&key("ctrl-a"));
                let second = paste(&mut c);
                c.paste_landed(second, Some(Pasted::new(copied.clone())));
                c.press(&key("home"));
                if delayed {
                    c.press(&key("right"));
                }
                c.press(&key("shift-right"));
                cut(&mut c, "a");
                if delayed {
                    c.paste_landed(first, Some(Pasted::new(copied)));
                }
                let (_, calls) = send_ready(&mut c);
                assert_eq!(calls[0].params["text"], expected, "{plain}, delayed={delayed}");
                assert!(calls[0].params.get("staged").is_none());
            }
        }
    }

    #[test]
    fn edits_replay_after_paste_strips_interleaved_chips_from_utf8() {
        for (edit, expected) in [
            ("cut", "界 🦀"),
            ("backspace", "界 🦀"),
            ("delete", "界 🦀"),
            ("type", "界 X🦀"),
            ("commit", "界 X🦀"),
        ] {
            for delayed in [false, true] {
                let mut c = ready();
                stage(&mut c, &["@au"]);
                c.commit_text(None, "界 ");
                stage(&mut c, &["@src"]);
                c.commit_text(None, "é🦀");
                let copied = copy_all(&mut c);
                assert_eq!(copied, "\u{fffc}界 \u{fffc}é🦀");
                c.press(&key("home"));
                let first = paste(&mut c);
                if !delayed {
                    c.paste_landed(first, Some(Pasted::new(copied.clone())));
                }
                c.press(&key("ctrl-a"));
                let second = paste(&mut c);
                c.paste_landed(second, Some(Pasted::new(copied.clone())));
                c.press(&key("end"));
                c.press(&key("left"));
                match edit {
                    "backspace" => {}
                    "delete" => { c.press(&key("left")); }
                    _ => { c.press(&key("shift-left")); }
                }
                match edit {
                    "cut" => cut(&mut c, "é"),
                    "type" => { c.commit_text(None, "X"); }
                    "commit" => {
                        let start = c.text()[..c.input.selection().start].encode_utf16().count();
                        let len = c.input.selected().encode_utf16().count();
                        c.commit_text(Some(start..start + len), "X");
                    }
                    key_name => { c.press(&key(key_name)); }
                }
                if delayed {
                    c.paste_landed(first, Some(Pasted::new(copied)));
                }
                let (_, calls) = send_ready(&mut c);
                assert_eq!(calls[0].params["text"], expected, "{edit}, delayed={delayed}");
                assert!(calls[0].params.get("staged").is_none());
            }
        }
    }

    #[test]
    fn cut_keeps_identically_pasted_chips_removed_when_an_older_paste_lands() {
        for queries in [&["@au"][..], &["@au", "@src"][..]] {
            let mut c = ready();
            stage(&mut c, queries);
            c.press(&key("home"));
            let older = paste(&mut c);
            let copied = copy_all(&mut c);
            assert_eq!(copied, "\u{fffc}".repeat(queries.len()));
            let same = paste(&mut c);
            c.paste_landed(same, Some(Pasted::new(copied.clone())));
            c.press(&key("ctrl-a"));
            cut(&mut c, &copied);
            assert_eq!(c.text(), "");

            c.paste_landed(older, Some(Pasted::new("X".into())));
            let (_, calls) = send_ready(&mut c);
            assert_eq!(calls[0].params["text"], "X", "{queries:?}");
            assert!(calls[0].params.get("staged").is_none());
        }
    }

    #[test]
    fn cutting_chips_and_utf8_after_an_identical_paste_leaves_the_uncut_suffix() {
        let mut c = ready();
        stage(&mut c, &["@au"]);
        c.commit_text(None, "界 ");
        stage(&mut c, &["@src"]);
        c.commit_text(None, "é🦀");
        c.press(&key("home"));
        let older = paste(&mut c);
        let copied = copy_all(&mut c);
        let same = paste(&mut c);
        c.paste_landed(same, Some(Pasted::new(copied)));
        c.press(&key("left"));
        c.press(&key("shift-home"));
        cut(&mut c, "\u{fffc}界 \u{fffc}é");
        assert_eq!(c.text(), "🦀");

        c.paste_landed(older, Some(Pasted::new("X".into())));
        let (_, calls) = send_ready(&mut c);
        assert_eq!(calls[0].params["text"], "🦀");
        assert!(calls[0].params.get("staged").is_none());
    }

    #[test]
    fn cut_still_takes_the_pasted_byte_when_replay_makes_the_paste_identical() {
        let mut c = ready();
        c.commit_text(None, "b!");
        c.press(&key("home"));
        let older = paste(&mut c);
        // Select the prefix, not the whole field: a full replacement can cancel the older paste.
        for k in ["end", "left", "shift-home"] {
            c.press(&key(k));
        }
        let newer = paste(&mut c);
        c.paste_landed(newer, Some(Pasted::new("ab".into())));
        assert_eq!(c.text(), "ab!");
        c.press(&key("home"));
        c.press(&key("shift-right"));
        cut(&mut c, "a");

        c.paste_landed(older, Some(Pasted::new("a".into())));
        let (_, calls) = send_ready(&mut c);
        assert_eq!(calls[0].params["text"], "b!");
        assert!(calls[0].params.get("staged").is_none());
    }

    #[test]
    fn a_no_op_platform_commit_anchors_to_the_same_chip_after_an_earlier_paste() {
        let mut c = ready();
        stage(&mut c, &["@au"]);
        c.commit_text(None, "🦀 ");
        stage(&mut c, &["@src"]);
        c.press(&key("home"));
        let older = paste(&mut c);
        // This explicit UTF-16 range names the code chip, not the current selection at Home.
        c.commit_text(Some(4..5), "\u{fffc}");
        c.press(&key("shift-left"));
        cut(&mut c, "\u{fffc}");

        c.paste_landed(older, Some(Pasted::new("X".into())));
        let (_, calls) = send_ready(&mut c);
        assert_eq!(calls[0].params["text"], "X[1]🦀");
        let staged = calls[0].params["staged"].as_array().unwrap();
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0]["target"]["object"], "obj_note");
    }

    #[test]
    fn an_open_picker_can_accept_its_query_after_an_identical_or_empty_paste() {
        for answer in [Some("@au"), Some(""), None] {
            let mut c = ready();
            c.commit_text(None, "@au");
            c.press(&key("ctrl-a"));
            assert!(c.picker_open());
            let id = paste(&mut c);
            assert!(!c.picker_open());
            c.paste_landed(id, answer.map(|text| Pasted::new(text.into())));
            assert!(c.picker_open(), "{answer:?}");
            c.press(&key("enter"));
            let (_, calls) = send_ready(&mut c);
            assert_eq!(calls[0].params["text"], "[1]");
            assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_note");
        }
    }

    #[test]
    fn escape_dismisses_the_picker_before_during_or_after_an_unchanged_paste() {
        for answer in [Some("@au"), Some(""), None] {
            for escape in ["before", "during", "after"] {
                let mut c = ready();
                c.commit_text(None, "@au");
                if escape == "before" {
                    assert!(matches!(c.press(&key("escape")), Pressed::Handled));
                }
                c.press(&key("ctrl-a"));
                let id = paste(&mut c);
                if escape == "during" {
                    assert!(matches!(c.press(&key("escape")), Pressed::Handled));
                }
                c.paste_landed(id, answer.map(|text| Pasted::new(text.into())));
                if escape == "after" {
                    assert!(matches!(c.press(&key("escape")), Pressed::Handled));
                }
                assert!(!c.picker_open(), "{answer:?}, Escape {escape}");
                c.press(&key("end"));
                c.press(&key("enter"));
                let (_, calls) = send_ready(&mut c);
                assert_eq!(calls[0].params["text"], "@au");
                assert!(calls[0].params.get("staged").is_none());
            }
        }
    }

    fn highlight_code_in_trailing_mention(c: &mut Composer) {
        for k in ["end", "left", "left", "shift-right", "shift-right"] {
            c.press(&key(k));
        }
        assert_eq!(c.input().selected(), " @");
        c.press(&key("down"));
        assert_eq!(match_id(c, c.matches()[c.cursor]), "obj_code");
    }

    #[test]
    fn an_unchanged_trailing_mention_keeps_its_highlight_unless_dismissed() {
        for answer in [Some(" @"), Some(""), None] {
            for escape in [None, Some("before"), Some("during"), Some("after")] {
                let mut c = ready();
                c.commit_text(None, "@au @");
                highlight_code_in_trailing_mention(&mut c);
                if escape == Some("before") {
                    c.press(&key("escape"));
                }
                let id = paste(&mut c);
                if escape == Some("during") {
                    c.press(&key("escape"));
                }
                c.paste_landed(id, answer.map(|text| Pasted::new(text.into())));
                if escape == Some("after") {
                    c.press(&key("escape"));
                }
                assert_eq!(c.text(), "@au @");
                assert_eq!(c.picker_open(), escape.is_none(), "{answer:?}, Escape {escape:?}");
                c.press(&key("end"));
                c.press(&key("enter"));
                let (_, calls) = send_ready(&mut c);
                if escape.is_none() {
                    assert_eq!(calls[0].params["text"], "@au [1]");
                    assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_code");
                } else {
                    assert_eq!(calls[0].params["text"], "@au @");
                    assert!(calls[0].params.get("staged").is_none());
                }
            }
        }
    }

    #[test]
    fn a_paste_that_changes_the_query_selects_the_first_new_match() {
        for dismissed in [false, true] {
            let mut c = ready();
            c.commit_text(None, "@au @");
            let older = dismissed.then(|| {
                c.press(&key("home"));
                paste(&mut c)
            });
            highlight_code_in_trailing_mention(&mut c);
            let id = paste(&mut c);
            if dismissed {
                assert!(matches!(c.press(&key("escape")), Pressed::Handled));
            }
            c.paste_landed(id, Some(Pasted::new(" @a".into())));
            if let Some(older) = older {
                assert!(!c.picker_open());
                c.paste_landed(older, None);
            }
            c.press(&key("enter"));
            let (_, calls) = send_ready(&mut c);
            assert_eq!(calls[0].params["text"], "@au [1]");
            assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_note");
        }
    }

    #[test]
    fn overlapping_pastes_preserve_the_original_highlight_in_either_reply_order() {
        for newer_first in [false, true] {
            let mut c = ready();
            c.commit_text(None, "@au @");
            highlight_code_in_trailing_mention(&mut c);
            let older = paste(&mut c);
            c.press(&key("ctrl-a"));
            let newer = paste(&mut c);
            if newer_first {
                c.paste_landed(newer, None);
            }
            c.paste_landed(older, Some(Pasted::new(" @".into())));
            if !newer_first {
                c.paste_landed(newer, None);
            }
            assert_eq!(c.text(), "@au @");
            c.press(&key("enter"));
            let (_, calls) = send_ready(&mut c);
            assert_eq!(calls[0].params["text"], "@au [1]", "newer reply first: {newer_first}");
            assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_code");
        }
    }

    #[test]
    fn an_earlier_paste_can_shift_the_query_without_overriding_the_highlight_or_escape() {
        for newer_first in [false, true] {
            for dismissed in [false, true] {
                let mut c = ready();
                c.commit_text(None, "@au @");
                c.press(&key("home"));
                let older = paste(&mut c);
                highlight_code_in_trailing_mention(&mut c);
                let newer = paste(&mut c);
                if dismissed {
                    assert!(matches!(c.press(&key("escape")), Pressed::Handled));
                }

                let mut replies = [(older, "lead "), (newer, " @")];
                if newer_first {
                    replies.reverse();
                }
                for (id, text) in replies {
                    c.paste_landed(id, Some(Pasted::new(text.into())));
                    if dismissed {
                        assert!(!c.picker_open(), "newer reply first: {newer_first}");
                    }
                }
                assert_eq!(c.text(), "lead @au @");
                c.press(&key("enter"));
                let (_, calls) = send_ready(&mut c);
                if dismissed {
                    assert_eq!(calls[0].params["text"], "lead @au @");
                    assert!(calls[0].params.get("staged").is_none());
                } else {
                    assert_eq!(calls[0].params["text"], "lead @au [1]");
                    assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_code");
                }
            }
        }
    }

    #[test]
    fn typing_after_pasting_selected_chips_continues_after_the_selection() {
        for (queries, tail, chip_only, expected) in [
            (&["@au"][..], "", false, "[1] next"),
            (&["@au", "@src"][..], "", false, "[1][2] next"),
            (&["@au"][..], " rest", false, "[1] rest next"),
            (&["@au"][..], " rest", true, "[1] next rest"),
        ] {
            let mut c = ready();
            stage(&mut c, queries);
            c.commit_text(None, tail);
            if chip_only {
                c.input.select(0..3);
            } else {
                c.press(&key("ctrl-a"));
            }
            let Pressed::Copy(copied) = c.press(&key("ctrl-c")) else { panic!("expected copy") };
            let end = copied.len();
            let id = paste(&mut c);
            c.paste_landed(id, Some(Pasted::new(copied)));
            assert_eq!(c.input.selection(), end..end);
            c.commit_text(None, " next");
            let (_, calls) = send_ready(&mut c);
            assert_eq!(calls[0].params["text"], expected);
            let staged = calls[0].params["staged"].as_array().unwrap();
            assert_eq!(staged[0]["target"]["object"], "obj_note");
            if queries.len() == 2 {
                assert_eq!(staged[1]["target"]["object"], "obj_code");
            }
        }
    }

    #[test]
    fn empty_or_nonmatching_marker_only_paste_keeps_the_selection() {
        for (draft, range, answer) in [
            ("plain", 0..5, ""),
            ("plain", 0..5, "\u{fffc}"),
            ("plain", 1..3, "\u{fffc}\u{fffc}"),
            ("\u{fffc}", 0..3, ""),
            ("\u{fffc}", 0..3, "\u{fffc}\u{fffc}"),
        ] {
            let mut c = ready();
            if draft == "\u{fffc}" {
                stage(&mut c, &["@au"]);
            } else {
                c.commit_text(None, draft);
            }
            c.input.select(range.clone());
            let id = paste(&mut c);
            c.paste_landed(id, Some(Pasted::new(answer.into())));
            assert_eq!(c.text(), draft);
            assert_eq!(c.input.selection(), range, "{draft:?}, pasted {answer:?}");
            let (_, calls) = send_ready(&mut c);
            if draft == "\u{fffc}" {
                assert_eq!(calls[0].params["text"], "[1]");
                assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_note");
            } else {
                assert_eq!(calls[0].params["text"], draft);
                assert!(calls[0].params.get("staged").is_none());
            }
        }
    }
}

mod r19_checks {
    use super::*;

    fn paste(c: &mut Composer) -> u64 {
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("expected paste") };
        id
    }

    fn reply(c: &mut Composer, id: u64, text: Option<&str>) {
        c.paste_landed(id, text.map(|text| Pasted::new(text.into())));
    }

    #[test]
    fn earlier_paste_does_not_override_down_in_a_later_query() {
        for (answer, query, expected, object) in [
            (None, " @", "@au [1]", "obj_code"),
            (Some(""), " @", "@au [1]", "obj_code"),
            (Some("x"), " @src", "@aux [1]", "obj_other"),
        ] {
            for delayed in [false, true] {
                let mut c = ready();
                c.items.push(item("obj_other", "code", "src/lib.rs", 25.));
                c.commit_text(None, "@au");
                let id = paste(&mut c);
                if !delayed {
                    reply(&mut c, id, answer);
                }
                c.commit_text(None, query);
                c.press(&key("down"));
                if delayed {
                    reply(&mut c, id, answer);
                }
                c.press(&key("enter"));
                let (_, calls) = send_ready(&mut c);
                assert_eq!(calls[0].params["text"], expected, "{answer:?}, delayed={delayed}");
                assert_eq!(calls[0].params["staged"][0]["target"]["object"], object);
            }
        }
    }

    #[test]
    fn selecting_a_paste_suffix_refilters_the_visible_query_while_waiting() {
        let mut c = ready();
        c.commit_text(None, "@src");
        for k in ["left", "left", "left", "shift-right", "shift-right", "shift-right"] {
            c.press(&key(k));
        }
        let id = paste(&mut c);
        assert!(c.picker_open());
        assert_eq!(c.items[c.matches[c.cursor]].id, "obj_note");
        reply(&mut c, id, Some("src"));
        c.press(&key("enter"));
        let (_, calls) = send_ready(&mut c);
        assert_eq!(calls[0].params["text"], "[1]");
        assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_code");
    }

    #[test]
    fn empty_paste_does_not_close_a_reopened_picker() {
        for answer in [None, Some("")] {
            for delayed in [false, true] {
                let mut c = ready();
                c.commit_text(None, "@au");
                c.press(&key("escape"));
                let id = paste(&mut c);
                if !delayed {
                    reply(&mut c, id, answer);
                }
                c.press(&key("left"));
                c.press(&key("end"));
                if delayed {
                    reply(&mut c, id, answer);
                }
                c.press(&key("enter"));
                let (_, calls) = send_ready(&mut c);
                assert_eq!(calls[0].params["text"], "[1]", "{answer:?}, delayed={delayed}");
                assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_note");
            }
        }
    }

    #[test]
    fn earlier_paste_does_not_undo_escape_in_a_later_query() {
        for delayed in [false, true] {
            let mut c = ready();
            c.commit_text(None, "@au");
            let id = paste(&mut c);
            if !delayed {
                reply(&mut c, id, Some("x"));
            }
            c.commit_text(None, " @src");
            c.press(&key("escape"));
            if delayed {
                reply(&mut c, id, Some("x"));
            }
            c.press(&key("enter"));
            let (_, calls) = send_ready(&mut c);
            assert_eq!(calls[0].params["text"], "@aux @src", "delayed={delayed}");
            assert!(calls[0].params.get("staged").is_none());
        }
    }

    #[test]
    fn overlapping_pastes_only_reopen_escape_for_a_changed_query() {
        for answer in [None, Some("src"), Some("au")] {
            for newer_first in [false, true] {
                let mut c = ready();
                c.commit_text(None, "@au");
                let older = paste(&mut c);
                c.commit_text(None, " @src");
                for k in ["left", "left", "left", "shift-right", "shift-right", "shift-right"] {
                    c.press(&key(k));
                }
                assert_eq!(c.input.selected(), "src");
                c.press(&key("escape"));
                let newer = paste(&mut c);
                if newer_first {
                    reply(&mut c, newer, answer);
                }
                reply(&mut c, older, Some("x"));
                if !newer_first {
                    reply(&mut c, newer, answer);
                }
                // An empty reply restores the selection; accept at its end without overwriting it.
                c.press(&key("end"));
                c.press(&key("enter"));
                let (_, calls) = send_ready(&mut c);
                if answer == Some("au") {
                    assert_eq!(calls[0].params["text"], "@aux [1]", "newer_first={newer_first}");
                    assert_eq!(calls[0].params["staged"][0]["target"]["object"], "obj_note");
                } else {
                    assert_eq!(calls[0].params["text"], "@aux @src", "{answer:?}, newer_first={newer_first}");
                    assert!(calls[0].params.get("staged").is_none());
                }
            }
        }
    }
}

mod r15_checks {
    use super::*;

    fn staged_and_confirmed(c: &mut Composer, query: &str) -> String {
        c.commit_text(None, query);
        c.press(&key("enter"));
        let (t, calls) = send_ready(c);
        let id = chip_id(&calls[0]);
        deliver(c, t, &calls);
        id
    }

    #[test]
    fn identity_swap_repaints_but_does_not_accept_dismissed_code() {
        let mut c = ready();
        let note = staged_and_confirmed(&mut c, "@au");
        c.press(&key("up"));
        c.commit_text(None, "@src");
        c.press(&key("enter"));
        for k in ["home", "shift-right"] {
            c.press(&key(k));
        }
        let Pressed::Paste(req) = c.press(&key("ctrl-v")) else { panic!("paste") };
        for k in ["right", "delete"] {
            c.press(&key(k));
        }
        c.commit_text(None, " @src");
        assert_eq!(c.tokens()[0].mention.tile(), "obj_code");
        c.press(&key("escape"));
        assert!(!c.picker_open());
        let view = (c.text().to_owned(), c.input.caret(), c.input.selection());
        r9_return(&mut c, "obj_omp", &note);
        assert!(c.paste_landed(req, None), "a chip-only swap must redraw");
        assert_eq!(view, (c.text().to_owned(), c.input.caret(), c.input.selection()));
        assert_eq!(c.tokens()[0].mention.tile(), "obj_note");
        assert!(!c.picker_open());
        c.press(&key("enter"));
        let (_, calls) = send_ready(&mut c);
        assert_eq!(calls[0].params["text"], "[1] @src");
        let staged = calls[0].params["staged"].as_array().unwrap();
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0]["target"]["object"], "obj_note");
    }

    #[test]
    fn dismissed_query_stays_dismissed_when_starting_an_empty_paste() {
        for pasted in [None, Some(Pasted::new(String::new()))] {
            let mut c = ready();
            c.commit_text(None, "@au");
            c.press(&key("escape"));
            let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
            assert!(!c.picker_open());
            assert!(!c.paste_landed(id, pasted));
            c.press(&key("enter"));
            let (_, calls) = send_ready(&mut c);
            assert_eq!(calls[0].params["text"], "@au");
            assert!(calls[0].params.get("staged").is_none());
        }
    }

    #[test]
    fn empty_cut_copy_and_no_op_edits_do_not_reopen_the_picker() {
        let mut c = ready();
        c.commit_text(None, "@au");
        c.press(&key("escape"));
        for k in ["ctrl-x", "ctrl-c", "end", "right", "shift-right", "delete"] {
            assert!(matches!(c.press(&key(k)), Pressed::Handled), "{k}");
            assert!(!c.picker_open(), "{k}");
        }
        assert!(!c.commit_text(None, ""));
        assert!(!c.commit_text(Some(0..3), "@au"));
        assert!(!c.uncompose(true));
        assert!(!c.picker_open());
        c.press(&key("enter"));
        let (_, calls) = send_ready(&mut c);
        assert_eq!(calls[0].params["text"], "@au");
        assert!(calls[0].params.get("staged").is_none());
    }

    fn displaced_code_word(replay: bool, suffix: &str) -> Composer {
        let mut c = ready();
        let other = staged_and_confirmed(&mut c, "@zsh");
        for query in ["@au", "@src"] {
            c.commit_text(None, query);
            c.press(&key("enter"));
        }
        let (t, original) = send_ready(&mut c);
        let ids: Vec<_> = original[0].params["staged"].as_array().unwrap().iter()
            .map(|token| token["id"].as_str().unwrap().to_owned()).collect();
        deliver(&mut c, t, &original);
        c.press(&key("up"));
        c.remove_mention(0);
        c.press(&key("end"));
        c.commit_text(None, " pre");
        let (t, pending) = send_ready(&mut c);
        assert_eq!(pending[0].params["text"], "[1] pre");
        c.commit_text(None, "tail");
        let viewer = c.viewer().to_owned();
        assert!(c.apply_receipt("composer.returned", &viewer, "obj_omp", &ids));
        assert_eq!(c.prompt_text(), "[1][2] tail");
        c.land(t, pending[0].kind.clone(), Err(Fault::Unsent));
        assert_eq!(c.prompt_text(), "[1] pre [2] tail");
        assert_eq!(c.tokens()[1].mention.tile(), "obj_note");
        let paste = replay.then(|| {
            let Pressed::Paste(id) = c.press(&key("ctrl-v")) else { panic!("paste") };
            id
        });
        c.remove_mention(1);
        assert_eq!(c.prompt_text(), "[1] pre tail");
        c.commit_text(None, suffix);
        assert_eq!(c.prompt_text(), format!("[1] pre{suffix} tail"));
        r9_return(&mut c, "obj_omp", &other);
        if let Some(id) = paste {
            assert!(c.paste_landed(id, None));
        }
        c.assert_metadata_invariants();
        c
    }

    #[test]
    fn a_hidden_copy_does_not_split_a_newly_typed_word_on_an_unrelated_return() {
        for replay in [false, true] {
            let mut c = displaced_code_word(replay, "fix");
            let (_, calls) = send_ready(&mut c);
            assert_eq!(calls[0].params["text"], "[1] [2] prefix tail", "replay={replay}");
        }
    }

    #[test]
    fn retry_rehomes_the_displaced_chip_and_only_restores_a_needed_space() {
        for suffix in ["fix", " fix"] {
            let mut c = displaced_code_word(false, suffix);
            let (t, retry) = r9_retry(&mut c, &["obj_omp"]);
            assert_eq!(retry[0].params["text"], "[1] pre");
            deliver(&mut c, t, &retry);
            let (_, calls) = send_ready(&mut c);
            assert_eq!(calls[0].params["text"], "[1] [2] fix tail", "suffix={suffix:?}");
            assert_eq!(calls[0].params["staged"][1]["target"]["object"], "obj_code");
        }
    }
}

mod r20_checks {
    use super::super::PICKER_ROWS;
    use super::*;

    #[test]
    fn delayed_paste_does_not_open_picker_after_close() {
        let mut c = ready();
        c.commit_text(None, "@au");
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else {
            panic!("expected paste");
        };
        c.press(&key("escape"));
        assert!(matches!(c.press(&key("escape")), Pressed::Closed));

        c.paste_landed(id, Some(Pasted::new("d".into())));
        assert!(!c.focused());
        assert!(!c.picker_open());
        assert!(c.matches().is_empty());
        assert_eq!(c.text(), "@aud");

        c.open();
        assert!(!c.picker_open());
        c.press(&key("enter"));
        assert_eq!(c.text(), "@aud\n");
        assert!(c.tokens().is_empty());
    }

    #[test]
    fn failed_send_does_not_open_picker_after_close() {
        let mut c = ready();
        c.commit_text(None, "@au");
        c.press(&key("escape"));
        let (ticket, calls) = send_ready(&mut c);
        assert!(matches!(c.press(&key("escape")), Pressed::Closed));

        c.land(ticket, calls[0].kind.clone(), Err(Fault::Unsent));
        assert!(!c.focused());
        assert!(!c.picker_open());
        assert!(c.matches().is_empty());
        assert_eq!(c.text(), "@au");

        c.open();
        assert!(!c.picker_open());
        c.press(&key("enter"));
        assert_eq!(c.text(), "@au\n");
        assert!(c.tokens().is_empty());
    }

    #[test]
    fn empty_paste_restores_highlight_only_if_the_row_is_visible() {
        let mut c = ready();
        c.commit_text(None, "@");
        c.press(&key("down"));
        assert_eq!(c.items[c.matches()[c.cursor]].id, "obj_code");
        c.press(&key("ctrl-a"));
        let Pressed::Paste(id) = c.press(&key("ctrl-v")) else {
            panic!("expected paste");
        };
        let mut items = std::mem::take(&mut c.items);
        items.extend((0..9).map(|i| item(&format!("obj_ahead_{i}"), "note", "Ahead", f64::from(i))));
        c.sync_items("brd_desk", "/repo", items, None);

        c.paste_landed(id, None);
        assert!(c.picker_open());
        assert!(c.matches()[PICKER_ROWS..].iter().any(|&i| c.items[i].id == "obj_code"));
        assert!(c.cursor < PICKER_ROWS);
        assert_eq!(c.items[c.matches()[c.cursor]].id, "obj_ahead_0");
        c.press(&key("enter"));
        assert_eq!(c.tokens()[0].mention.tile(), "obj_ahead_0");
    }
}
