use super::*;
use crate::viewer::web_engine::sent;

#[test]
fn every_profile_name_has_its_own_directory_inside_the_apps() {
    let dirs: Vec<_> = [
        None, Some("work"), Some("Work"), Some("work "), Some("../work"), Some("a/b"), Some("a_b"), Some("."), Some(".."),
        Some("~"), Some("прoфиль"), Some(&"x".repeat(65)), Some(&"x".repeat(66)),
    ].into_iter().map(profile_dir).collect();
    assert_eq!(dirs[0], "default");
    assert_eq!((&*dirs[1], &*dirs[3]), ("work", "work"), "spaces around a name are not part of it");
    for (index, dir) in dirs.iter().enumerate() {
        assert!(!dir.contains(['/', '.', '\\']) && dir.len() < 80, "{dir}");
        let same = dirs.iter().filter(|other| other.eq_ignore_ascii_case(dir)).count();
        assert_eq!(same, if index == 1 || index == 3 { 2 } else { 1 }, "{dir} is two profiles'");
    }
    assert_eq!(profile_dir(Some("")), "default");
}

#[test]
fn a_download_never_replaces_a_file_or_leaves_its_folder() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Downloads");
    let put = |name: &str| {
        let staged = dir.path().join("guid");
        fs::write(&staged, name).unwrap();
        save(&staged, &folder, &file_name(name)).unwrap()
    };
    assert_eq!(put("a.tar.gz"), "a.tar.gz");
    assert_eq!(put("a.tar.gz"), "a 2.tar.gz");
    assert_eq!(put("a.tar.gz"), "a 3.tar.gz");
    assert_eq!(put("../../.profile"), "-..-.profile");
    assert_eq!(put(".bashrc"), "bashrc");
    assert_eq!(put("  \n "), "download");
    assert_eq!(fs::read_to_string(folder.join("a 2.tar.gz")).unwrap(), "a.tar.gz");
    let long = put(&format!("{}.pdf", "é".repeat(300)));
    assert!(long.len() <= 255 && long.ends_with("é.pdf"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "a file is left outside of the folder");
}

#[test]
fn the_desktop_says_where_downloads_go() {
    let home = Path::new("/home/ada");
    let dir = |text: &str| user_dir(text, home);
    assert_eq!(dir("# a\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Téléchargements\"\n"), Some("/home/ada/Téléchargements".into()));
    assert_eq!(dir("XDG_DOWNLOAD_DIR=\"/data/in\""), Some("/data/in".into()));
    assert_eq!(dir("XDG_DOWNLOAD_DIR=\"$HOME\""), Some("/home/ada".into()));
    assert_eq!(dir("XDG_DOWNLOAD_DIR=\"in\""), None);
    assert_eq!(dir(""), None);
}

fn tile() -> Tile {
    Tile { url: "https://example.com/".into(), intent: None, profile: None, frame: Frame { x: 0., y: 0., w: 720., h: 460. }, size: [718., 404.] }
}

/// A tile with a page that no browser has, and the calls that the page gets.
fn open() -> (BrowserHost, Arc<Tab>, Arc<Live>, Receiver<web_engine::Queued>) {
    let (host, _) = BrowserHost::new(Arc::default(), Some("/none".into()));
    let board = BoardKey::new(easl_desktop::Link::Relay(easl_desktop::Relay::command("a").unwrap()), "brd_a".into());
    let tab = host.0.put(&board, "obj_a", tile());
    let (page, calls) = Page::fake();
    let live = Live {
        page,
        shared: Arc::downgrade(&host.0),
        profile: Arc::new(Profile::new("/none/default".into())),
        tab: Mutex::new(Arc::downgrade(&tab)),
        opener: None,
        state: Mutex::new(State { visible: true, told_shown: true, ..State::default() }),
        changed: Signal::default(),
        cast: Mutex::default(),
        fresh: Signal::default(),
        questions: Mutex::default(),
        left: OnceLock::new(),
        over: channel::bounded(1),
    };
    let live = Arc::new(live);
    *lock(&tab.live) = Some(live.clone());
    (host, tab, live, calls)
}

fn local(tab: &Tab) -> Receiver<Output> {
    let (output, outputs) = channel::unbounded();
    lock(&tab.show).local = Some(Local {
        ticket: 1, output, shape: Shape { size: [718., 404.], density: 2., light: false }, page: None, wheel: Wheels::default(), acted: None, clipboard: None,
    });
    outputs
}

fn hear(live: &Arc<Live>, method: &str, params: Value) {
    live.page.feed(method, params);
    let event = smol::block_on(live.page.event()).unwrap();
    live.hear(event);
}

fn calls(queued: &Receiver<web_engine::Queued>) -> Vec<(String, Value)> {
    std::iter::from_fn(|| queued.try_recv().ok()).map(|call| {
        let mut call = sent(&call);
        (call["method"].as_str().unwrap().to_owned(), call["params"].take())
    }).collect()
}

fn go_to(live: &Arc<Live>, url: &str) {
    hear(live, "Page.frameNavigated", json!({"type": "Navigation", "frame": {"id": "T", "url": url}}));
}

/// A wait must not be done with the page that is being left.
#[test]
fn a_wait_after_a_navigation_is_for_the_page_that_comes() {
    let (_host, _, live, _calls) = open();
    let is = |until: &Until| lock(&live.state).is(until);
    assert!(!is(&Until::Interactive), "nothing is loaded yet");
    go_to(&live, "https://example.com/");
    hear(&live, "Page.frameStartedLoading", json!({"frameId": "T"}));
    hear(&live, "Page.domContentEventFired", json!({}));
    assert!(is(&Until::Interactive) && !is(&Until::Complete));
    hear(&live, "Page.loadEventFired", json!({}));
    assert!(!is(&Until::Complete), "a frame still loads");
    hear(&live, "Page.frameStoppedLoading", json!({"frameId": "T"}));
    assert!(is(&Until::Complete));

    let went = live.going();
    assert!(!is(&Until::Interactive) && !is(&Until::Complete), "the old page answered for the new one");
    // A frame of the page is not the page.
    hear(&live, "Page.frameNavigated", json!({"frame": {"id": "F", "parentId": "T", "url": "https://ads.example/"}}));
    assert!(!is(&Until::Interactive) && live.url() == "https://example.com/");
    go_to(&live, "https://example.com/b");
    assert!(!is(&Until::Interactive));
    hear(&live, "Page.domContentEventFired", json!({}));
    assert!(is(&Until::Interactive));
    live.arrived(went);
    assert_eq!(live.url(), "https://example.com/b");
}

#[test]
fn the_board_navigates_a_page_but_the_pages_own_report_does_not() {
    let (_host, tab, live, queued) = open();
    go_to(&live, "https://example.com/");
    let navigated = || calls(&queued).into_iter().filter(|(method, _)| method == "Page.navigate").map(|(_, params)| params["url"].clone()).collect::<Vec<_>>();
    navigated();
    let intent = |rev: u64, url: &str| Some((rev, url.to_owned(), Actor::Agent("obj_t".into())));
    tab.update(Tile { url: "https://example.com/reported".into(), ..tile() });
    assert_eq!(navigated(), [] as [Value; 0]);
    let asked = Tile { url: "https://example.com/asked".into(), intent: intent(4, "https://example.com/asked"), ..tile() };
    tab.update(asked.clone());
    assert_eq!(navigated(), ["https://example.com/asked"]);
    assert_eq!(tab.actor(), Actor::Agent("obj_t".into()), "the agent who asked has the credit");
    // The page goes on by itself; the board keeps what it once asked for.
    tab.update(Tile { url: "https://example.com/next".into(), ..asked });
    assert_eq!(navigated(), [] as [Value; 0]);
}

#[test]
fn a_page_is_hidden_after_its_agent_and_gone_a_while_later_but_not_under_a_viewer() {
    let now = Instant::now();
    let mut show = Show { driven: Some(now + DRIVEN), ..Show::default() };
    assert_eq!(show.due(), Some(now + DRIVEN));
    show.idle = Some(now + DRIVEN);
    assert_eq!(show.due(), Some(now + DRIVEN + RELEASE));
    let (_host, tab, live, queued) = open();
    lock(&live.state).window = Some(7);
    lock(&tab.shared.upgrade().unwrap().pages).insert("T".into(), Arc::downgrade(&live));
    let turned = || calls(&queued).into_iter().filter(|(method, _)| method == "Browser.setWindowBounds")
        .map(|(_, params)| params["bounds"]["windowState"].clone()).collect::<Vec<_>>();
    tab.settle();
    assert_eq!(turned(), ["minimized"], "nobody uses the page");
    let _output = local(&tab);
    tab.settle();
    assert_eq!(turned(), ["normal"]);
    assert_eq!(lock(&tab.show).due(), None, "a page in view has a timer");
    lock(&tab.show).driven = Some(Instant::now() + DRIVEN);
    lock(&tab.show).local = None;
    tab.settle();
    assert_eq!(turned(), [] as [Value; 0], "an agent still uses it");
}

/// Two tabs of one window: the one behind would stop, though both tiles are in view.
#[test]
fn pages_that_share_a_window_both_run() {
    let (host, tab, live, queued) = open();
    let _output = local(&tab);
    let (_other, _, popup, others) = open();
    for (name, live) in [("T", &live), ("P", &popup)] {
        lock(&live.state).window = Some(7);
        lock(&host.0.pages).insert(name.into(), Arc::downgrade(live));
    }
    host.0.dress(7);
    let focus = [("Emulation.setFocusEmulationEnabled".to_owned(), json!({"enabled": true}))];
    assert_eq!((calls(&queued), calls(&others)), (focus.to_vec(), focus.to_vec()));
    lock(&popup.state).visible = false;
    host.0.dress(7);
    assert_eq!(calls(&others), [("Emulation.setFocusEmulationEnabled".to_owned(), json!({"enabled": false}))]);
    assert_eq!(calls(&queued), [], "hiding one hid the other");
}

#[test]
fn a_page_asks_whoever_used_it_and_goes_on_when_nobody_is_there() {
    let (_host, tab, live, queued) = open();
    let asks = |kind: &str| hear(&live, "Page.javascriptDialogOpening", json!({"type": kind, "url": "https://example.com/a?b", "message": "Sure?", "defaultPrompt": ""}));
    let answers = || calls(&queued).into_iter().filter(|(method, _)| method == "Page.handleJavaScriptDialog").map(|(_, params)| params).collect::<Vec<_>>();
    asks("confirm");
    assert_eq!(answers(), [json!({"accept": false})]);
    asks("beforeunload");
    assert_eq!(answers(), [json!({"accept": true})], "an agent's page could not be left");

    let output = local(&tab);
    asks("confirm");
    assert_eq!(answers(), [] as [Value; 0]);
    let Ok(Output::Dialog(dialog)) = output.try_recv() else { panic!("the user was not asked") };
    assert_eq!((&*dialog.origin, &*dialog.message), ("https://example.com", "Sure?"));
    let other = Asked::Stream("str_1".into());
    let given = || Given::Answer(AnswerValue::Accept);
    assert_eq!(smol::block_on(live.answer(&other, &dialog.id, given())).unwrap_err().code, "not_found", "another viewer answered");
    smol::block_on(live.answer(&Asked::Local(1), &dialog.id, given())).unwrap();
    assert_eq!(answers(), [json!({"accept": true})]);
    assert_eq!(smol::block_on(live.answer(&Asked::Local(1), &dialog.id, given())).unwrap_err().code, "not_found");

    asks("alert");
    live.dismiss(&Asked::Local(1));
    assert_eq!(answers(), [json!({"accept": false})], "the page still waits for a tile that is gone");
}

#[test]
fn input_reaches_the_page_at_its_own_scale_and_is_let_go_of() {
    let (_host, _, live, queued) = open();
    live.lay([700., 400.], 1.5);
    calls(&queued);
    let mut held = Held::default();
    for event in [
        json!({"kind": "mouse", "action": "down", "x": 100, "y": 20, "button": "middle"}),
        json!({"kind": "scroll", "x": 10, "y": 10, "dx": 0, "dy": -4, "precise": true}),
        json!({"kind": "key", "action": "down", "code": 122, "chars": "\u{f704}", "plain": "\u{f704}"}),
    ] {
        held.note(&event);
        live.act(&event);
    }
    let sent = calls(&queued);
    assert_eq!((&sent[0].1["x"], &sent[0].1["y"], &sent[0].1["button"], &sent[0].1["buttons"]), (&json!(150.), &json!(30.), &json!("middle"), &json!(4)));
    assert_eq!((&sent[1].1["x"], &sent[1].1["deltaY"]), (&json!(15.), &json!(6.)));
    assert_eq!((&sent[2].1["key"], &sent[2].1["windowsVirtualKeyCode"]), (&json!("F1"), &json!(112)));
    for event in held.release() {
        live.act(&event);
    }
    let up: Vec<_> = calls(&queued).into_iter().map(|(_, params)| params["type"].clone()).collect();
    assert_eq!(up, ["mouseReleased", "keyUp"], "the page keeps a button or a key down");
    assert_eq!(held.release().count(), 0);
}

#[test]
fn only_the_words_of_a_failure_are_said() {
    for (code, words) in [
        ("net::ERR_CONNECTION_REFUSED", "connection refused"), ("ERR_NAME_NOT_RESOLVED", "server not found"),
        ("ERR_CERT_DATE_INVALID", "secure connection failed"), ("ERR_TOO_MANY_REDIRECTS", "too many redirects"), ("", "failed to load"),
    ] {
        assert_eq!(failure_words(code), words);
    }
}
