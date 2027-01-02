use super::*;
use serde_json::json;
use std::time::{Duration, Instant};

const COMMANDS: [(&str, &str); 2] = [("selectTool", "Select"), ("drawTool", "Draw")];

/// A palette with one button, whose label is `label` and the presses so far.
fn palette(label: &str) -> String {
    format!(
        r#"export default {{
            api: 1,
            permissions: [{{ command: "drawTool" }}],
            state: {{ presses: 0 }},
            view: ({{ presses }}) => [{{ place: "float", title: "Tools", instead: "tools", items: [
                {{ type: "button", label: `{label} ${{presses}}`, icon: true, press: {{ command: "drawTool" }} }},
                {{ type: "button", label: "Count", press: {{ set: {{ presses: presses + 1 }} }} }},
            ] }}],
        }};"#
    )
}

/// A mod that shows what `code` gives, as text.
fn says(code: &str) -> String {
    format!(r#"export default {{ api: 1, view: () => [{{ place: "float", items: [{{ type: "text", text: String({code}) }}] }}] }};"#)
}

struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn mods(&self) -> Mods {
        let mut mods = Mods::open(self.0.path().join(FOLDER), COMMANDS.to_vec());
        mods.take(Ask::Read);
        mods
    }

    fn write(&self, name: &str, source: &str) {
        fs::write(self.0.path().join(FOLDER).join(name), source).unwrap();
    }
}

fn draw() -> Permission {
    Permission::Command("drawTool".into())
}

fn allow(one: &Mod) -> Ask {
    Ask::Allow { name: one.name.clone(), generation: one.generation, permissions: one.asks.clone() }
}

fn accept(mods: &mut Mods, one: &Mod, press: Press) -> Result<(Generation, Act), smol::channel::TryRecvError> {
    let (reply, action) = smol::channel::bounded(1);
    mods.take(Ask::Activate { name: one.name.clone(), generation: one.generation, press, reply });
    action.try_recv()
}

fn activate(mods: &mut Mods, one: &Mod, press: Press) -> Result<Act, smol::channel::TryRecvError> {
    accept(mods, one, press).map(|(_, act)| act)
}

fn reset_request() -> (Ask, Receiver<Result<(), Arc<str>>>) {
    let (reply, receipt) = smol::channel::bounded(1);
    (Ask::Reset { reply }, receipt)
}

fn reset_mods(mods: &mut Mods) -> Result<(), Arc<str>> {
    let (ask, receipt) = reset_request();
    mods.take(ask);
    receipt.try_recv().unwrap()
}

fn change(one: &Mod, presses: u32) -> Ask {
    let changes = json!({"presses": presses}).as_object().unwrap().clone();
    Ask::Change { name: one.name.clone(), generation: one.generation, changes }
}

fn only(mods: &Mods) -> Mod {
    let [one] = &*mods.shown() else { panic!("{:?}", mods.shown()) };
    one.clone()
}

/// The first text or label of the mod, or none while it shows nothing.
fn first(one: &Mod) -> Option<String> {
    match one.panels.first()?.items.first()? {
        Item::Text { text, .. } | Item::Button { label: text, .. } => Some(text.to_string()),
        other => panic!("{other:?}"),
    }
}

fn press(one: &Mod, at: usize) -> Press {
    let Item::Button { press, .. } = &one.panels[0].items[at] else { panic!("{one:?}") };
    press.clone()
}

/// What is wrong with a mod of this source.
fn refusal(source: &str) -> String {
    let home = Home::new();
    let mut mods = home.mods();
    home.write("pen.js", source);
    mods.take(Ask::Read);
    let one = only(&mods);
    assert_eq!(first(&one), None, "{one:?}");
    one.error.as_ref().unwrap_or_else(|| panic!("{one:?}")).to_string()
}

#[test]
fn a_palette_shows_and_its_button_acts_only_once_its_user_allows_it() {
    let home = Home::new();
    let mut mods = home.mods();
    assert!(mods.shown().is_empty() && mods.engine.is_none());
    home.write("pen.js", &palette("Pen"));
    mods.take(Ask::Read);
    let waits = only(&mods);
    assert_eq!((first(&waits), waits.asks.as_slice(), waits.error.as_deref()), (None, &[draw()][..], None));
    mods.take(allow(&waits));
    let shows = only(&mods);
    assert_eq!((first(&shows).as_deref(), shows.asks.len()), (Some("Pen 0"), 0));
    assert_eq!((shows.panels[0].place, shows.panels[0].instead), (Place::Float, Some(Part::Tools)));
    let (pen, count) = (press(&shows, 0), press(&shows, 1));
    assert_eq!(activate(&mut mods, &shows, pen.clone()), Ok(Act::Command("drawTool".into())));
    let Ok(Act::Set(changes)) = activate(&mut mods, &shows, count) else { panic!("{shows:?}") };
    mods.take(Ask::Change { name: shows.name.clone(), generation: shows.generation, changes });
    assert_eq!(first(&only(&mods)).as_deref(), Some("Pen 1"));

    // A button from before does nothing once the user takes that back.
    mods.take(Ask::Revoke { name: "pen".into() });
    let revoked = only(&mods);
    assert_eq!((first(&revoked), revoked.asks.as_slice()), (None, &[draw()][..]));
    assert!(activate(&mut mods, &shows, pen).is_err());
    assert_eq!(only(&home.mods()).asks, [draw()]);
}

#[test]
fn allow_neither_preapproves_other_permissions_nor_approves_an_edited_file() {
    let home = Home::new();
    let mut mods = home.mods();
    let select = Permission::Command("selectTool".into());
    let read = Permission::Call("board.get".into());
    let needs_both = |label| palette(label).replace("permissions: [", "permissions: [{ call: 'board.get' }, ");

    home.write("pen.js", &needs_both("Pen"));
    mods.take(Ask::Read);
    let pending = only(&mods);
    mods.take(Ask::Allow {
        name: pending.name.clone(), generation: pending.generation, permissions: vec![read.clone(), draw(), select.clone()],
    });
    mods.take(Ask::Allow {
        name: pending.name.clone(), generation: pending.generation, permissions: vec![draw(), draw()],
    });
    assert_eq!(only(&mods).asks, [read.clone(), draw()]);
    assert!(only(&mods).panels.is_empty());

    // The same request after an edit still needs a fresh approval, even before the watcher fires.
    home.write("pen.js", &needs_both("Edited"));
    mods.take(allow(&pending));
    let edited = only(&mods);
    assert_eq!(edited.asks, [read.clone(), draw()]);
    assert!(edited.panels.is_empty());
    mods.take(Ask::Allow { name: edited.name.clone(), generation: edited.generation, permissions: vec![draw(), read] });
    assert_eq!(first(&only(&mods)).as_deref(), Some("Edited 0"));

    home.write("pen.js", &palette("Select").replace("drawTool", "selectTool"));
    mods.take(Ask::Read);
    let pending = only(&mods);
    assert_eq!(pending.asks, [select]);
    assert_eq!(first(&pending).as_deref(), Some("Edited 0"));
}

#[test]
fn old_buttons_and_results_cannot_change_an_off_revoked_removed_or_replaced_mod() {
    let home = Home::new();
    let mut mods = home.mods();
    home.write("pen.js", &palette("Pen"));
    mods.take(Ask::Read);
    mods.take(allow(&only(&mods)));

    let (reset, receipt) = reset_request();
    for stop in [
        Some(Ask::Turn { name: "pen".into(), on: false }),
        Some(reset),
        Some(Ask::Revoke { name: "pen".into() }),
        None,
    ] {
        let shown = only(&mods);
        let count = press(&shown, 1);
        assert!(matches!(activate(&mut mods, &shown, count.clone()), Ok(Act::Set(_))));
        match stop {
            Some(ask) => mods.take(ask),
            // In particular, a button can't run between removal and a watcher notification.
            None => fs::remove_file(home.0.path().join("mods/pen.js")).unwrap(),
        }
        assert!(activate(&mut mods, &shown, count.clone()).is_err());
        mods.take(change(&shown, 7));
        assert!(mods.shown().iter().all(|one| one.panels.is_empty()));

        home.write("pen.js", &palette("Back"));
        mods.take(Ask::Read);
        mods.take(Ask::Turn { name: "pen".into(), on: true });
        let pending = only(&mods);
        if !pending.asks.is_empty() { mods.take(allow(&pending)); }
        let back = only(&mods);
        assert_eq!(first(&back).as_deref(), Some("Back 0"));
        assert!(activate(&mut mods, &shown, count).is_err());
        mods.take(change(&shown, 7));
        assert_eq!(first(&only(&mods)).as_deref(), Some("Back 0"));
    }
    assert_eq!(receipt.try_recv().unwrap(), Ok(()));

    let shown = only(&mods);
    mods.take(change(&shown, 2));
    mods.take(change(&shown, 9));
    let changed = only(&mods);
    assert_eq!(first(&changed).as_deref(), Some("Back 2"));
    assert!(activate(&mut mods, &changed, press(&shown, 1)).is_err());

    home.write("pen.js", &palette("Different"));
    mods.take(change(&changed, 7));
    assert_eq!(first(&only(&mods)).as_deref(), Some("Different 0"));
}

#[test]
fn pending_results_survive_view_updates_but_not_replacing_the_source() {
    let home = Home::new();
    let mut mods = home.mods();
    home.write("pen.js", &palette("Pen"));
    mods.take(Ask::Read);
    mods.take(allow(&only(&mods)));
    let shown = only(&mods);
    let (version, _) = accept(&mut mods, &shown, press(&shown, 0)).unwrap();
    let complete = |n: u32| Ask::Complete { name: shown.name.clone(), version, key: "presses".into(), value: n.into() };
    mods.take(change(&shown, 2));
    mods.take(complete(3_u32));
    assert_eq!(first(&only(&mods)).as_deref(), Some("Pen 3"));
    mods.take(complete(4_u32));
    assert_eq!(first(&only(&mods)).as_deref(), Some("Pen 4"));
    home.write("pen.js", &palette("New"));
    mods.take(complete(5_u32));
    assert_eq!(first(&only(&mods)).as_deref(), Some("New 0"));
}

#[test]
fn removed_permissions_and_deleted_mods_require_a_new_approval() {
    let home = Home::new();
    let mut mods = home.mods();
    let name = "pen.js";
    home.write(name, &palette("Pen"));
    mods.take(Ask::Read);
    mods.take(allow(&only(&mods)));
    home.write(name, &says("'No permission needed'"));
    mods.take(Ask::Read);
    assert_eq!(first(&only(&mods)).as_deref(), Some("No permission needed"));
    home.write(name, &palette("Back"));
    mods.take(Ask::Read);
    assert_eq!(only(&mods).asks, [draw()]);
    mods.take(allow(&only(&mods)));
    fs::remove_file(home.0.path().join(FOLDER).join(name)).unwrap();
    assert!(home.mods().shown().is_empty());
    home.write(name, &palette("Back"));
    assert_eq!(only(&home.mods()).asks, [draw()]);
}

#[test]
fn replacing_a_mod_in_two_steps_keeps_its_last_accepted_version() {
    let home = Home::new();
    let mut mods = home.mods();
    home.write("pen.js", &palette("Pen"));
    mods.take(Ask::Read);
    mods.take(allow(&only(&mods)));
    let file = mods.dir.join("pen.js");
    fs::rename(&file, mods.dir.join("pen.js~")).unwrap();
    mods.take(Ask::Read);
    assert!(mods.shown().is_empty());
    home.write("pen.js", "export default {");
    mods.take(Ask::Read);
    let restored = only(&mods);
    assert_eq!(first(&restored).as_deref(), Some("Pen 0"));
    assert!(restored.error.is_some() && restored.asks.is_empty());

    fs::remove_file(&file).unwrap();
    mods.take(Ask::Read);
    mods.missing_since.insert("pen".into(), Instant::now() - SAVE_GAP);
    home.write("pen.js", &palette("New"));
    mods.take(Ask::Read);
    assert_eq!(only(&mods).asks, [draw()]);
}

#[test]
fn turning_a_mod_off_preserves_its_last_good_until_access_is_revoked() {
    let home = Home::new();
    let mut mods = home.mods();
    home.write("pen.js", &palette("Pen"));
    mods.take(Ask::Read);
    mods.take(allow(&only(&mods)));
    home.write("pen.js", "export default {");
    let turn = |on| Ask::Turn { name: "pen".into(), on };
    mods.take(turn(false));
    let mut reopened = home.mods();
    assert!(only(&reopened).panels.is_empty() && only(&reopened).permissions.as_ref() == [draw()]);
    reopened.take(turn(true));
    assert_eq!(first(&only(&reopened)).as_deref(), Some("Pen 0"));
    reopened.take(Ask::Revoke { name: "pen".into() });
    assert!(only(&reopened).permissions.is_empty() && only(&reopened).panels.is_empty());
}

#[test]
fn a_second_viewer_cannot_run_a_revoked_action_or_apply_a_result_after_off_on() {
    let home = Home::new();
    let mut first_viewer = home.mods();
    home.write("pen.js", &palette("Pen"));
    first_viewer.take(Ask::Read);
    first_viewer.take(allow(&only(&first_viewer)));
    let mut second_viewer = home.mods();
    let shown = only(&second_viewer);

    first_viewer.take(Ask::Turn { name: "pen".into(), on: false });
    first_viewer.take(Ask::Turn { name: "pen".into(), on: true });
    second_viewer.take(change(&shown, 7));
    assert_eq!(first(&only(&second_viewer)).as_deref(), Some("Pen 0"));

    let shown = only(&second_viewer);
    first_viewer.take(Ask::Revoke { name: "pen".into() });
    assert!(activate(&mut second_viewer, &shown, press(&shown, 0)).is_err());
    assert_eq!(only(&second_viewer).asks, [draw()]);
    assert_eq!(only(&home.mods()).asks, [draw()]);
}

#[test]
fn a_revocation_in_another_viewer_is_not_overwritten_by_an_unsaved_grant() {
    let home = Home::new();
    let mut first_viewer = home.mods();
    home.write("pen.js", &palette("Pen"));
    first_viewer.take(Ask::Read);

    let way = home.0.path().join(FOLDER).join(format!("{KEPT}.{}.new", std::process::id()));
    fs::create_dir(&way).unwrap();
    first_viewer.take(allow(&only(&first_viewer)));
    let local = only(&first_viewer);
    assert_eq!(first(&local).as_deref(), Some("Pen 0"));

    fs::remove_dir(&way).unwrap();
    home.mods().take(Ask::Revoke { name: local.name.clone() });
    assert!(activate(&mut first_viewer, &local, press(&local, 0)).is_err());
    assert_eq!(only(&first_viewer).asks, [draw()]);
    assert_eq!(only(&home.mods()).asks, [draw()]);
}

#[cfg(unix)]
#[test]
fn a_mod_symlink_is_not_executed_and_a_temporary_symlink_is_not_overwritten() {
    use std::os::unix::fs::symlink;

    let home = Home::new();
    let mut mods = home.mods();
    let target = home.0.path().join("outside.js");
    let source = palette("Pen");
    fs::write(&target, &source).unwrap();
    let dir = home.0.path().join(FOLDER);
    symlink(&target, dir.join("pen.js")).unwrap();
    mods.take(Ask::Read);
    let refused = only(&mods);
    assert!(refused.panels.is_empty() && refused.asks.is_empty() && refused.error.is_some());

    fs::remove_file(dir.join("pen.js")).unwrap();
    home.write("pen.js", &source);
    mods.take(Ask::Read);
    symlink(&target, dir.join(format!("{KEPT}.{}.new", std::process::id()))).unwrap();
    mods.take(allow(&only(&mods)));
    assert_eq!(fs::read_to_string(&target).unwrap(), source);
    assert_eq!(only(&home.mods()).asks, [draw()]);
}

#[test]
fn a_file_that_is_broken_or_asks_for_more_leaves_the_last_good_version_also_over_a_restart() {
    let home = Home::new();
    let mut mods = home.mods();
    home.write("pen.js", &palette("Pen"));
    mods.take(Ask::Read);
    mods.take(allow(&only(&mods)));
    let more = palette("New").replace("permissions: [", r#"permissions: [{ run: ["rm", "-r", "x"] }, "#);
    let undeclared = palette("New").replacen(r#"press: { command: "drawTool" }"#, r#"press: { command: "selectTool" }"#, 1);
    for (source, error) in [
        ("export default {", Some("mod.js:1")),
        (&undeclared, Some(r#"the button "New 0" needs {"command":"selectTool"} in permissions"#)),
        (&palette("New").replace("api: 1", "api: 2"), Some("api 1")),
        (&more, None),
    ] {
        home.write("pen.js", source);
        mods.take(Ask::Read);
        for one in [only(&mods), only(&home.mods())] {
            assert_eq!(first(&one).as_deref(), Some("Pen 0"), "{source}");
            assert_eq!(&*one.permissions, [draw()]);
            match error {
                Some(error) => assert!(one.error.as_ref().is_some_and(|said| said.contains(error)), "{one:?}"),
                None => assert_eq!(one.asks, [Permission::Run(["rm", "-r", "x"].map(String::from).to_vec())]),
            }
        }
    }
    home.write("pen.js", &palette("Fixed"));
    mods.take(Ask::Read);
    assert_eq!((first(&only(&mods)).as_deref(), only(&mods).error), (Some("Fixed 0"), None));

    fs::remove_file(home.0.path().join("mods/pen.js")).unwrap();
    mods.take(Ask::Read);
    assert!(mods.shown().is_empty() && mods.engine.is_none());
}

#[test]
fn what_cannot_be_saved_holds_until_the_app_quits_and_says_so() {
    let home = Home::new();
    let mut mods = home.mods();
    home.write("pen.js", &palette("Pen"));
    mods.take(Ask::Read);
    // In the way of the file that takes the place of the kept one.
    let way = home.0.path().join(FOLDER).join(format!("{KEPT}.{}.new", std::process::id()));
    fs::create_dir(&way).unwrap();
    mods.take(allow(&only(&mods)));
    mods.take(change(&only(&mods), 2));
    let one = only(&mods);
    assert_eq!(first(&one).as_deref(), Some("Pen 2"), "{one:?}");
    assert!(one.error.is_some_and(|error| error.contains(KEPT)));
    assert_eq!(only(&home.mods()).asks, [draw()]);

    mods.take(Ask::Turn { name: "pen".into(), on: false });
    assert!(only(&mods).panels.is_empty() && !only(&mods).on);
    fs::remove_dir(&way).unwrap();
    mods.take(Ask::Turn { name: "pen".into(), on: true });
    assert_eq!(first(&only(&home.mods())).as_deref(), Some("Pen 0"));
}

#[test]
fn a_reset_keeps_an_approved_mod_off_through_repairs_and_late_results() {
    let home = Home::new();
    let mut mods = home.mods();
    home.write("pen.js", &palette("Pen"));
    mods.take(Ask::Read);
    mods.take(allow(&only(&mods)));
    let shown = only(&mods);
    let (version, _) = accept(&mut mods, &shown, press(&shown, 0)).unwrap();
    home.write("pen.js", "export default {");
    assert_eq!(reset_mods(&mut mods), Ok(()));
    assert_eq!(fs::read_to_string(mods.dir.join("pen.js")).unwrap(), "export default {");

    // A new broken draft must not bring back the last good version.
    home.write("pen.js", "export default [");
    mods.take(Ask::Read);
    for one in [only(&mods), only(&home.mods())] {
        assert!(!one.on && one.panels.is_empty() && one.error.is_none(), "{one:?}");
        assert_eq!(one.permissions.as_ref(), [draw()]);
    }

    home.write("pen.js", &palette("Again"));
    mods.take(Ask::Read);
    assert!(!only(&mods).on);
    mods.take(Ask::Turn { name: "pen".into(), on: true });
    mods.take(Ask::Complete { name: shown.name, version, key: "presses".into(), value: 9.into() });
    assert_eq!((only(&mods).on, first(&only(&mods)).as_deref()), (true, Some("Again 0")));
}

#[test]
fn reset_keeps_an_unreadable_mod_off_when_its_draft_is_readable_again() {
    let home = Home::new();
    let mut mods = home.mods();
    home.write("pen.js", &palette("Pen"));
    mods.take(Ask::Read);
    mods.take(allow(&only(&mods)));

    let path = home.0.path().join(FOLDER).join("pen.js");
    let backup = path.with_extension("bak");
    fs::rename(&path, &backup).unwrap();
    assert_eq!(reset_mods(&mut mods), Ok(()));
    fs::rename(&backup, &path).unwrap();
    mods.take(Ask::Read);
    for shown in [only(&mods), only(&home.mods())] {
        assert!(!shown.on && shown.panels.is_empty());
    }

    mods.take(Ask::Turn { name: "pen".into(), on: true });
    assert_eq!(first(&only(&mods)).as_deref(), Some("Pen 0"));
    for i in 0..MODS { home.write(&format!("a{i:02}.js"), "export default {}"); }
    assert_eq!(reset_mods(&mut mods), Ok(()));
    fs::remove_file(path.with_file_name("a00.js")).unwrap();
    mods.take(Ask::Read);
    let pen = mods.shown().iter().find(|one| &*one.name == "pen").cloned().unwrap();
    assert!(!pen.on && pen.panels.is_empty());
    mods.take(Ask::Turn { name: "pen".into(), on: true });
    assert_eq!(mods.shown().iter().find(|one| &*one.name == "pen").and_then(first).as_deref(), Some("Pen 0"));
}

#[test]
fn a_reset_keeps_an_absent_mod_off_across_a_restart_without_retaining_its_grant() {
    let home = Home::new();
    let mut mods = home.mods();
    home.write("pen.js", &palette("Pen"));
    mods.take(Ask::Read);
    mods.take(allow(&only(&mods)));
    fs::remove_file(mods.dir.join("pen.js")).unwrap();
    assert_eq!(reset_mods(&mut mods), Ok(()));
    assert!(home.mods().shown().is_empty());

    home.write("pen.js", &palette("Back"));
    let mut reopened = home.mods();
    let one = only(&reopened);
    assert!(!one.on && one.panels.is_empty() && one.permissions.is_empty());
    reopened.take(Ask::Turn { name: one.name, on: true });
    let one = only(&reopened);
    assert_eq!(one.asks, [draw()]);
    assert!(one.panels.is_empty());
}

#[test]
fn a_reset_receipt_reports_a_storage_failure_even_when_the_mod_is_already_off_in_memory() {
    let home = Home::new();
    let mut mods = home.mods();
    home.write("pen.js", &palette("Pen"));
    mods.take(Ask::Read);
    mods.take(allow(&only(&mods)));

    let blocked = mods.dir.join(format!("{KEPT}.{}.new", std::process::id()));
    fs::create_dir(&blocked).unwrap();
    assert!(reset_mods(&mut mods).unwrap_err().contains(KEPT));
    assert!(!only(&mods).on && only(&mods).panels.is_empty());
    assert_eq!(first(&only(&home.mods())).as_deref(), Some("Pen 0"));
    assert!(reset_mods(&mut mods).unwrap_err().contains(KEPT));

    fs::remove_dir(&blocked).unwrap();
    assert_eq!(reset_mods(&mut mods), Ok(()));
    assert!(!only(&home.mods()).on);
}

#[test]
fn code_reaches_nothing_outside_and_each_run_starts_anew() {
    let engine = Engine::new().unwrap();
    let text = |code: &str| {
        let json: Value = serde_json::from_str(&engine.describe(&says(code), "{}")?).unwrap();
        Ok::<_, String>(json["view"][0]["items"][0]["text"].as_str().unwrap().to_owned())
    };
    let ways = "['fetch','XMLHttpRequest','WebSocket','require','process','std','os','Deno','Bun','setTimeout','print','WebAssembly'].filter(x => x in globalThis)";
    assert_eq!(text(ways).unwrap(), "");
    assert_eq!(text("(globalThis.seen = (globalThis.seen ?? 0) + 1)").unwrap(), "1");
    assert_eq!(text("(globalThis.seen = (globalThis.seen ?? 0) + 1)").unwrap(), "1");
    for import in ["fs", "os", "./other.js", "/etc/passwd", "https://example.com/x.js"] {
        let error = engine.describe(&format!("import * as x from {import:?};\n{}", says("x")), "{}").unwrap_err();
        assert!(error.contains("could not load module"), "{error}");
        assert!(text(&format!("import({import:?})")).is_ok_and(|text| text == "[object Promise]"));
    }
}

#[test]
fn a_run_ends_within_its_time_memory_and_stack() {
    let engine = Engine::new().unwrap();
    let run = |body: &str| {
        let from = Instant::now();
        let error = engine.describe(&format!("export default {{ api: 1, view() {{ {body} }} }}"), "{}").unwrap_err();
        assert!(from.elapsed() < Duration::from_secs(8), "{body}: {:?}", from.elapsed());
        error
    };
    for endless in ["for (;;);", "/(a+)+b/.test('a'.repeat(99))", "const a = []; for (;;) { a.push(1); a.length = 0; }"] {
        assert_eq!(run(endless), "it ran for over 2 s", "{endless}");
    }
    let memory = run("const a = []; for (;;) a.push(new Uint8Array(1 << 20).fill(1));");
    assert!(memory.contains("memory"), "{memory}");
    run("const deep = () => deep() + 1; return deep();");
    run("return 'x'.repeat(2 << 20);");
    assert!(engine.describe(&says("1"), "{}").is_ok());
}

#[test]
fn what_is_not_in_the_contract_is_refused_and_says_where() {
    let item = |item: &str| format!(
        r#"export default {{ api: 1, view: () => [{{ place: "float", items: [{item}] }}] }};"#
    );
    let button = |press: &str| item(&format!(r#"{{ type: "button", label: "Go", press: {press} }}"#));
    for (source, error) in [
        (button("() => 1"), "press is a function"),
        (button("{ key: 'a' }"), "unknown variant `key`"),
        (button("{ call: { method: 'session.spawn' } }"), "not a method that a mod can call"),
        (button("{ run: { command: ['id'] } }"), r#"needs {"run":["id"]} in permissions"#),
        (says("''"), "is not a text"),
        (says("'x'.repeat(501)"), "is not a text"),
        (says("null.x"), "cannot read property 'x' of null at view (mod.js:1:"),
        (item("{ type: 'agents', limit: 0 }"), "an agents item must show 1 to 24 rows"),
        (item("{ type: 'agents', limit: 25 }"), "an agents item must show 1 to 24 rows"),
        (says("1").replace("float", "middle"), "unknown variant `middle`"),
        (says("1").replace("api: 1,", "api: 1, keys: 'Enter',"), "unknown field `keys`"),
        (says("1").replace("api: 1,", "api: 1, permissions: [{ command: 'nope' }],"), "no command \"nope\""),
        (says("1").replace("api: 1,", "api: 1, permissions: [{ file: '/etc/passwd' }],"), "unknown variant `file`"),
        ("export const a = 1;".into(), ""),
        (format!("{}{}", says("1"), " ".repeat(FILE as usize)), "not a file of up to"),
    ] {
        let said = refusal(&source);
        assert!(said.contains(error), "{source}\n{said}");
    }
}

#[test]
fn what_its_user_allows_reads_as_what_it_lets_a_mod_do() {
    let run = |command: &[&str]| Permission::Run(command.iter().map(|part| (*part).to_owned()).collect());
    for (permission, says) in [
        (draw(), "Draw"),
        (Permission::Call("object.delete".into()), "Change the board (object.delete)"),
        (Permission::Call("object.create".into()), "Change the board and run any program (object.create)"),
        (run(&["git", "fetch", "--all"]), "Run on the board's computer: git fetch --all"),
        (run(&["sh", "-c", "a b\n\u{202e}c"]), r#"Run on the board's computer: sh -c "a b\n\u{202e}c""#),
    ] {
        assert_eq!(permission.says(&COMMANDS), says);
    }
}

#[test]
fn the_guide_and_its_example_are_this_versions() {
    let home = Home::new();
    let mut mods = home.mods();
    let read = |name: &str| fs::read_to_string(home.0.path().join(FOLDER).join(name)).unwrap();
    let (guide, types) = (read("AGENTS.md"), read("easl.d.ts"));
    for text in [&guide, &types] {
        assert!(text.contains(env!("CARGO_PKG_VERSION")) && !text.contains("EASL_VERSION"));
    }
    assert!(types.contains("| \"drawTool\"") && types.contains("| \"object.create\"") && !types.contains("COMMANDS") && !types.contains("METHODS"));
    let example = guide.split_once("```js").and_then(|(_, rest)| rest.split_once("```")).unwrap().0;
    home.write("pen.js", example);
    mods.take(Ask::Read);
    let one = only(&mods);
    assert_eq!((one.asks.len(), one.error.as_deref()), (2, None));
    mods.take(allow(&one));
    assert_eq!(only(&mods).panels[0].place, Place::Float);
}

#[test]
fn following_sends_only_changes_and_ends_with_its_channels() {
    let home = Home::new();
    let ((ask, asks), (send, shown)) = (smol::channel::unbounded(), smol::channel::unbounded());
    let running = smol::spawn(follow(home.0.path().join(FOLDER), COMMANDS.to_vec(), asks, send));
    smol::block_on(async {
        let (reset, receipt) = reset_request();
        ask.send(reset).await.unwrap();
        assert_eq!(receipt.recv().await.unwrap(), Ok(()));
        home.write("pen.js", &palette("Pen"));
        ask.send(Ask::Read).await.unwrap();
        let pending = shown.recv().await.unwrap();
        assert_eq!(pending[0].asks, [draw()]);
        ask.send(Ask::Read).await.unwrap();
        ask.send(allow(&pending[0])).await.unwrap();
        let pen = shown.recv().await.unwrap();
        assert_eq!(first(&pen[0]).as_deref(), Some("Pen 0"));
        ask.send(change(&pen[0], 7)).await.unwrap();
        assert_eq!(first(&shown.recv().await.unwrap()[0]).as_deref(), Some("Pen 7"));
        let (reset, receipt) = reset_request();
        ask.send(reset).await.unwrap();
        assert_eq!(receipt.recv().await.unwrap(), Ok(()));
        let off = shown.recv().await.unwrap();
        assert!(!off[0].on && off[0].panels.is_empty());
        let (reset, receipt) = reset_request();
        ask.send(reset).await.unwrap();
        assert_eq!(receipt.recv().await.unwrap(), Ok(()));
        drop(ask);
        running.await;
        assert!(shown.recv().await.is_err());
    });
}
