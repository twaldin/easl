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

#[cfg(unix)]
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
pub(in crate::viewer) fn open() -> (BrowserHost, Arc<Tab>, Arc<Live>, Receiver<web_engine::Queued>) {
    open_on(easl_desktop::Link::Relay(easl_desktop::Relay::command("a").unwrap()))
}

/// The same on a board of `link`, which the app shows.
pub(in crate::viewer) fn open_on(link: easl_desktop::Link) -> (BrowserHost, Arc<Tab>, Arc<Live>, Receiver<web_engine::Queued>) {
    let (host, _) = BrowserHost::new(Arc::default(), Some("/dev/null".into()));
    let board = BoardKey::new(link, "brd_a".into());
    *lock(&host.0.shown) = Some(board.clone());
    let tab = host.0.put(&board, "obj_a", tile());
    let (live, queued) = page(&host, None);
    *lock(&live.tab) = Arc::downgrade(&tab);
    *lock(&tab.live) = Some(live.clone());
    (host, tab, live, queued)
}

/// A new page of `profile`, in which no browser can start.
fn page(host: &BrowserHost, profile: Option<&str>) -> (Arc<Live>, Receiver<web_engine::Queued>) {
    let (page, calls) = Page::fake();
    let live = Live {
        page,
        shared: Arc::downgrade(&host.0),
        profile: host.0.profile(profile).unwrap_or_else(|_| panic!("it has a place")),
        tab: Mutex::default(),
        opener: None,
        state: Mutex::new(State { visible: true, told_shown: true, ..State::default() }),
        changed: Signal::default(),
        cast: Mutex::default(),
        fresh: Signal::default(),
        questions: Mutex::default(),
        search: AsyncMutex::default(),
        file_drag: AsyncMutex::default(),
        file_over: AtomicI64::new(0),
        left: OnceLock::new(),
        over: channel::bounded(1),
    };
    (Arc::new(live), calls)
}

#[test]
fn a_file_drag_does_not_upload_to_the_document_that_replaced_its_page() {
    let (_host, _tab, live, queued) = open();
    let drag = FileDrag::new(live.clone(), &[PathBuf::from("/tmp/proof-file")]);
    lock(&live.state).document = next_document();
    let sent = smol::block_on(drag.drop_at([40., 40.]).recv());
    assert_ne!(sent, Ok(true));
    assert!(calls(&queued).into_iter().all(|(method, _)| method != "Input.dispatchDragEvent"));
}

/// Where the page was sent.
fn went(queued: &Receiver<web_engine::Queued>) -> Vec<Value> {
    calls(queued).into_iter().filter(|(method, _)| method == "Page.navigate").map(|(_, mut params)| params["url"].take()).collect()
}

fn local(tab: &Tab) -> Receiver<Output> {
    let (output, outputs) = channel::unbounded();
    lock(&tab.show).local = Some(Local {
        ticket: 1, output, shape: Shape { size: [718., 404.], density: 2., light: false }, page: None, wheel: Wheels::default(), acted: None, clipboard: None,
        primary_paste: None,
    });
    outputs
}

pub(in crate::viewer) fn hear(live: &Arc<Live>, method: &str, params: Value) {
    live.page.feed(method, params);
    let event = smol::block_on(live.page.event()).unwrap();
    live.hear(event);
}

pub(in crate::viewer) fn calls(queued: &Receiver<web_engine::Queued>) -> Vec<(String, Value)> {
    std::iter::from_fn(|| queued.try_recv().ok()).map(|call| {
        let mut call = sent(&call);
        (call["method"].as_str().unwrap().to_owned(), call["params"].take())
    }).collect()
}

pub(in crate::viewer) fn go_to(live: &Arc<Live>, url: &str) {
    hear(live, "Page.frameNavigated", json!({"type": "Navigation", "frame": {"id": "T", "url": url}}));
}

/// The browser shows its own page about `url`, which does not load.
pub(in crate::viewer) fn fails(live: &Arc<Live>, url: &str) {
    hear(live, "Page.frameNavigated", json!({
        "type": "Navigation", "frame": {"id": "T", "url": "chrome-error://chromewebdata/", "unreachableUrl": url},
    }));
}

/// The page's own script world is there, in the document that came last.
fn context(live: &Arc<Live>, id: &str) {
    hear(live, "Runtime.executionContextCreated", json!({"context": {"uniqueId": id, "name": WORLD, "auxData": {"frameId": "T"}}}));
}

/// The next script that the page is to run, once it is there.
async fn script(queued: &Receiver<web_engine::Queued>) -> Value {
    loop {
        let call = sent(&queued.recv().await.unwrap());
        if call["method"] == "Runtime.evaluate" {
            return call;
        }
    }
}

fn command(method: &str, params: Value) -> Command {
    Command::parse(method, &params).unwrap_or_else(|_| panic!("{method} is a command"))
}

/// A page of 8 by 8 pixels that goes over a connection.
fn streamed() -> (BrowserHost, Arc<Live>, Receiver<web_engine::Queued>) {
    let (host, _, live, queued) = open();
    live.lay([8., 8.], 1.);
    live.cast(Some(Format::Streamed));
    calls(&queued);
    (host, live, queued)
}

pub(in crate::viewer) fn draws(live: &Arc<Live>, id: i64, data: &str) {
    let [width, height] = lock(&live.state).pixels;
    hear(live, "Page.screencastFrame", json!({"sessionId": id, "data": data, "metadata": {"deviceWidth": width, "deviceHeight": height}}));
}

/// Whether the browser is asked for the page as it is now.
fn asked_again(queued: &Receiver<web_engine::Queued>, within: Duration) -> bool {
    let until = Instant::now() + within;
    while Instant::now() < until {
        if calls(queued).iter().any(|(method, _)| method == "Page.startScreencast") {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    false
}

const SOON: Duration = Duration::from_secs(20);
const NEVER: Duration = Duration::from_millis(400);

/// Chrome drops the last frame of some pages that come to rest: a click then showed nothing, for good.
#[test]
fn what_a_page_at_rest_looks_like_is_shown_though_the_browser_dropped_its_last_frame() {
    let (_host, live, queued) = streamed();
    draws(&live, 1, "before");
    let shown = live.frame(0).unwrap();
    assert!(asked_again(&queued, SOON), "nobody looked at the page at rest");
    draws(&live, 2, "after");
    let after = live.frame(shown.number).expect("the page looks otherwise now");
    assert_eq!(after.data(), Some("after"));
    assert!(!asked_again(&queued, NEVER), "a page at rest is drawn without end");

    // Its user does something, and the browser drops nothing.
    live.act(&json!({"kind": "mouse", "action": "down", "x": 1, "y": 1}));
    draws(&live, 3, "moved");
    let moved = live.frame(after.number).unwrap();
    assert!(asked_again(&queued, SOON));
    draws(&live, 4, "moved");
    assert!(live.frame(moved.number).is_none(), "a viewer gets a picture that it has");
    assert!(calls(&queued).contains(&("Page.screencastFrameAck".into(), json!({"sessionId": 4}))), "the browser waits for it");
}

/// The one frame of what a click did, or of a page that loaded, may be the one that is dropped. The page was
/// drawn once more before that.
#[test]
fn a_page_that_was_used_or_loaded_is_drawn_again_though_the_browser_says_nothing() {
    for loads in [true, false] {
        let (_host, live, queued) = streamed();
        draws(&live, 1, "before");
        assert!(asked_again(&queued, SOON));
        draws(&live, 2, "before");
        if loads {
            hear(&live, "Page.frameStoppedLoading", json!({"frameId": "T"}));
        } else {
            live.act(&json!({"kind": "mouse", "action": "down", "x": 1, "y": 1}));
        }
        // It took a while.
        for id in 3..5 {
            assert!(asked_again(&queued, SOON), "what came of it is never shown");
            draws(&live, id, "before");
        }
        lock(&live.cast).acted = Instant::now().checked_sub(USED);
        asked_again(&queued, CALM);
        assert!(!asked_again(&queued, CALM + NEVER), "a page that nobody uses is drawn without end");
    }
}

#[test]
fn a_page_whose_frames_nobody_takes_is_not_taken_for_one_at_rest() {
    let (_host, live, queued) = streamed();
    for id in 1..=3 {
        draws(&live, id, &format!("frame {id}"));
    }
    assert!(!asked_again(&queued, NEVER), "a slow viewer has the page drawn again and again");
    assert_eq!(live.frame(0).unwrap().data(), Some("frame 3"));
    assert!(asked_again(&queued, SOON), "what the browser dropped meanwhile is never shown");
}

#[test]
fn a_caret_that_blinks_has_its_page_drawn_again_only_now_and_then() {
    let (_host, live, queued) = streamed();
    draws(&live, 1, "on");
    assert!(asked_again(&queued, SOON));
    draws(&live, 2, "on");
    draws(&live, 3, "off");
    assert!(!asked_again(&queued, NEVER));
}

#[test]
fn the_board_is_not_told_where_a_page_went_that_did_not_load() {
    let (_host, tab, live, _queued) = open();
    go_to(&live, "https://example.com/approve");
    fails(&live, "http://localhost:54545/callback?code=secret");
    let told = lock(&tab.report).url.as_ref().map(|(url, _)| url.clone());
    assert_eq!(told.as_deref(), Some("https://example.com/approve"));
    go_to(&live, "http://localhost:54545/done");
    let told = lock(&tab.report).url.as_ref().map(|(url, _)| url.clone());
    assert_eq!(told.as_deref(), Some("http://localhost:54545/done"));
}

#[test]
fn a_second_retry_waits_for_the_first_one() {
    let (_host, _tab, live, queued) = open();
    let retried = || {
        live.go(Go::Reload);
        live.go(Go::Reload);
        calls(&queued).iter().filter(|(method, _)| method == "Page.reload").count()
    };
    fails(&live, "http://localhost:54545/callback?code=secret");
    calls(&queued);
    assert_eq!(retried(), 1, "a sign-in code was used twice");
    fails(&live, "http://localhost:54545/callback?code=secret");
    assert_eq!(retried(), 1, "it is not tried again after it failed again");
    go_to(&live, "http://localhost:54545/done");
    assert_eq!(retried(), 2, "a page that is there loads as often as it is asked to");
}

#[test]
fn two_retries_at_the_same_moment_are_one() {
    let (_host, _tab, live, queued) = open();
    let start = std::sync::Barrier::new(4);
    for _ in 0..2000 {
        fails(&live, "http://localhost:54545/callback?code=secret");
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    start.wait();
                    live.go(Go::Reload);
                });
            }
        });
        assert_eq!(calls(&queued).iter().filter(|(method, _)| method == "Page.reload").count(), 1, "a sign-in code was used twice");
    }
}

#[test]
fn only_a_local_middle_click_can_paste_the_desktops_selection() {
    let (_host, tab, live, _queued) = open();
    let outputs = local(&tab);
    let told = || live.told("primary-paste", Value::Null, 0);
    told();
    assert!(outputs.is_empty(), "a browser click that was not the desktop user's asked for the selection");
    tab.user(&live, &json!({"kind": "mouse", "action": "up", "button": "middle", "x": 1, "y": 1}), &mut Held::default());
    told();
    assert!(matches!(outputs.try_recv(), Ok(Output::PastePrimary(document)) if document == live.document()));
    told();
    assert!(outputs.is_empty(), "one click asked for the selection twice");
}

/// It may be a password.
#[test]
fn what_waits_behind_a_paste_does_not_reach_another_page() {
    let (_host, tab, live, queued) = open();
    let _outputs = local(&tab);
    go_to(&live, "https://example.com/");
    let given = |leaves: bool| {
        calls(&queued);
        let page = live.clone();
        let (send, input) = channel::unbounded();
        for event in [
            Input::Paste(Box::pin(async move {
                if leaves {
                    go_to(&page, "https://other.example/");
                }
                Some(Clip { text: Some("pasted".into()), ..Clip::default() })
            })),
            Input::Event(json!({"kind": "text", "text": "typed"})),
            Input::Event(json!({"kind": "mouse", "action": "up", "x": 1, "y": 1})),
        ] {
            assert!(send.try_send(event).is_ok());
        }
        send.close();
        smol::block_on(tab.drive(&live, &input, &channel::unbounded().0, &mut Held::default()));
        calls(&queued).into_iter().filter(|(method, _)| method.starts_with("Input."))
            .map(|(_, params)| params["text"].as_str().or(params["type"].as_str()).unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(given(false), ["pasted", "typed", "mouseReleased"]);
    assert_eq!(given(true), ["mouseReleased"], "a button stays down, or the new page was typed into");
}

/// Its tile goes with a window that closed itself, but not with one that failed.
#[test]
fn a_page_that_says_too_much_has_not_closed_its_window() {
    for floods in [false, true] {
        let (_host, _, live, _calls) = open();
        go_to(&live, "https://example.com/");
        if floods {
            // One more than wait for the app to hear them.
            for _ in 0..=4096 {
                live.page.feed("Page.loadEventFired", json!({}));
            }
        }
        live.page.destroy();
        smol::block_on(live.clone().run(None));
        assert_eq!((live.is_over(), live.closed_itself()), (true, !floods));
    }
}

/// A tile that is another person's from now on must not go on with the sign-ins of the last one.
#[test]
fn a_tile_that_names_another_profile_gets_another_page() {
    let (host, tab, live, queued) = open();
    go_to(&live, "https://example.com/");
    let shape = Shape { size: [718., 404.], density: 1., light: false };
    let (sender, input) = channel::unbounded();
    let (output, outputs) = channel::unbounded();
    let ready = async || while !matches!(outputs.recv().await, Ok(Output::ScrollGestures(_))) {};
    let typed = async |queued: &Receiver<web_engine::Queued>| loop {
        let call = sent(&queued.recv().await.unwrap());
        if call["method"] == "Input.insertText" {
            return call["params"]["text"].clone();
        }
    };
    let text = |text: &str| assert!(sender.try_send(Input::Event(json!({"kind": "text", "text": text}))).is_ok());
    let click = tab.run(command("browser.click", json!({"selector": "a"})), None);
    let shows = tab.show(shape, input, sender.clone(), output);
    let ((shown, clicked), ()) = smol::block_on(future::zip(future::zip(shows, click), async {
        ready().await;
        text("before");
        assert_eq!(typed(&queued).await, "before");
        let kept = host.0.adopting.lock().await;
        tab.update(Tile { profile: Some("work".into()), ..tile() });
        assert!(live.is_over() && tab.live().is_none(), "the old sign-ins are still used");
        // The tile waits for its next page by then.
        future::yield_now().await;
        text("for the old page");
        // One that was on its way when the profile changed.
        let (late, _) = page(&host, None);
        assert!(!tab.hold(&late, true));
        let (next, queued) = page(&host, Some("work"));
        assert!(tab.hold(&next, true));
        go_to(&next, "https://example.com/");
        context(&next, "U");
        hear(&next, "Page.domContentEventFired", json!({}));
        drop(kept);
        ready().await;
        text("after");
        assert_eq!(typed(&queued).await, "after");
        assert!(tab.live().is_some_and(|live| Arc::ptr_eq(&live, &next)));
        sender.close();
    }));
    assert!(shown.is_ok());
    assert_eq!(clicked.unwrap_err().code, "js_error", "the click went on in the other profile");
}

/// An address that someone gave the tile meanwhile, rather than the one that the page was at.
#[test]
fn a_page_that_comes_back_goes_where_the_board_sent_it_once() {
    let (host, tab, live, _calls) = open();
    let sent = |rev: u64, url: &str| Tile { url: url.into(), intent: Some((rev, url.into(), Actor::User)), ..tile() };
    go_to(&live, "https://example.com/");
    live.leave();
    tab.update(sent(4, "https://example.com/asked"));
    // The board hears late of where the page was.
    tab.ended(&live);
    tab.update(Tile { url: "https://example.com/".into(), ..sent(4, "https://example.com/asked") });
    let (next, queued) = page(&host, None);
    assert!(tab.hold(&next, true));
    assert_eq!(went(&queued), ["https://example.com/asked"]);

    go_to(&next, "https://example.com/on");
    next.leave();
    tab.ended(&next);
    let (last, queued) = page(&host, None);
    assert!(tab.hold(&last, true));
    assert_eq!(went(&queued), ["https://example.com/on"], "it was sent there again");
}

/// A wait can be longer than a page stays without anyone.
#[test]
fn a_page_stays_while_a_call_runs_on_it() {
    let (_host, tab, live, queued) = open();
    go_to(&live, "https://example.com/");
    context(&live, "U");
    let wait = tab.run(command("browser.wait", json!({"selector": "#later", "timeout_ms": 600_000})), None);
    let (waited, ()) = smol::block_on(future::zip(wait, async {
        let call = script(&queued).await;
        // The time after its last use is up.
        lock(&tab.show).driven = Some(Instant::now());
        tab.settle();
        assert!(lock(&live.state).visible, "the page is hidden, and may stand still");
        assert_eq!(lock(&tab.show).due(), None, "the page goes though it is waited for");
        live.page.reply(&call, json!({"result": {"type": "object", "value": {"value": true}}}));
    }));
    assert!(waited.is_ok());
    assert!(lock(&tab.show).due().is_some(), "nothing ends the page any more");
}

/// The page may leave while the browser is waited for, or before its scripts can run.
#[test]
fn an_agent_fills_only_the_page_that_was_there_when_it_asked() {
    for early in [true, false] {
        let (host, tab, live, queued) = open();
        go_to(&live, "https://example.com/");
        hear(&live, "Page.domContentEventFired", json!({}));
        calls(&queued);
        let kept = early.then(|| smol::block_on(host.0.adopting.lock()));
        let fill = tab.run(command("browser.fill", json!({"selector": "#q", "text": "secret"})), None);
        let (filled, ()) = smol::block_on(future::zip(fill, async {
            go_to(&live, "https://other.example/");
            context(&live, "U");
            hear(&live, "Page.domContentEventFired", json!({}));
            drop(kept);
        }));
        assert_eq!(filled.unwrap_err().code, "js_error", "early: {early}");
        assert!(calls(&queued).iter().all(|(method, _)| method != "Runtime.evaluate"), "the new page was filled");
    }
}

/// A page may open windows, play sound and more once it believes that its user pressed something.
#[test]
fn a_page_that_is_only_looked_at_does_not_take_it_for_the_user() {
    let (_host, tab, live, queued) = open();
    go_to(&live, "https://example.com/");
    context(&live, "U");
    hear(&live, "Page.domContentEventFired", json!({}));
    for (method, params, acts) in [
        ("browser.snapshot", json!({}), false),
        ("browser.url.get", json!({}), false),
        ("browser.wait", json!({"selector": "a"}), false),
        ("browser.click", json!({"selector": "a"}), true),
    ] {
        let (_, gesture) = smol::block_on(future::zip(tab.run(command(method, params), None), async {
            let call = script(&queued).await;
            live.page.reply(&call, json!({"result": {"type": "object", "value": {"value": true}}}));
            call["params"]["userGesture"].clone()
        }));
        assert_eq!(gesture, acts, "{method}");
    }
}

/// The address of a page that did not load may hold a sign-in code, and who moves the page writes it to the board.
#[test]
fn a_page_that_did_not_load_tells_the_address_that_its_board_has() {
    let (_host, tab, live, queued) = open();
    let tells = || {
        let answers = async {
            let call = script(&queued).await;
            live.page.reply(&call, json!({"result": {"type": "string", "value": "Orders"}}));
        };
        let (told, ()) = smol::block_on(future::zip(tab.run(command("browser.url.get", json!({})), None), answers));
        let told = told.unwrap_or_else(|_| panic!("it did not answer"));
        (told["url"].as_str().unwrap().to_owned(), told["loaded"].clone(), told["popups"].clone())
    };
    let ready = || {
        context(&live, "U");
        hear(&live, "Page.domContentEventFired", json!({}));
    };
    go_to(&live, "https://example.com/approve");
    ready();
    assert_eq!(tells(), ("https://example.com/approve".into(), json!(true), json!(false)));
    let saved = lock(&tab.tile).url.clone();
    fails(&live, "http://localhost:54545/callback?code=secret");
    ready();
    assert_eq!(tells(), (saved, json!(false), json!(false)));
}

/// The browser would open these itself, without a question.
#[cfg(target_os = "linux")]
#[test]
fn a_link_of_another_app_waits_for_the_user_who_followed_it() {
    let (_host, tab, live, _calls) = open();
    go_to(&live, "https://example.com/");
    hear(&live, "Page.domContentEventFired", json!({}));
    let output = local(&tab);
    let asked = |url: &str| {
        hear(&live, "Page.frameRequestedNavigation", json!({"frameId": "T", "url": url, "disposition": "currentTab"}));
        std::iter::from_fn(|| output.try_recv().ok())
            .filter_map(|output| if let Output::Dialog(dialog) = output { Some(dialog.message) } else { None })
            .collect::<Vec<_>>()
    };
    assert_eq!(asked("mailto:ada@example.com"), [""; 0], "a page asked by itself");
    tab.acted();
    for url in ["mailto:ada@example.com", "slack:channel"] {
        assert_eq!(asked(url), [format!("Open {url} in its app?")]);
    }
    assert_eq!(asked("https://example.com/b"), [""; 0]);
    lock(&live.state).navigating = 0;
    asked("mailto:ada@example.com");
    assert!(lock(&live.state).is(&Until::Interactive), "the page was waited for as if it left");
}

/// The browser loads a link that the user opens aside before the app can listen to it.
#[test]
fn a_page_that_loaded_before_it_was_listened_to_is_taken_as_it_is() {
    let (_host, tab, live, queued) = open();
    live.catch_up(&json!({"frameTree": {"frame": {"id": "T", "url": "https://example.com/aside", "urlFragment": "#b"}}}));
    assert_eq!(live.url(), "https://example.com/aside#b");
    let soon = Instant::now() + Duration::from_secs(10);
    let (loaded, ()) = smol::block_on(future::zip(tab.until(&Until::Complete, soon), async {
        loop {
            let call = sent(&queued.recv().await.unwrap());
            match call["method"].as_str() {
                Some("Page.createIsolatedWorld") => {
                    context(&live, "U");
                    live.page.reply(&call, json!({"executionContextId": 2}));
                }
                Some("Runtime.evaluate") => {
                    return live.page.reply(&call, json!({"result": {"type": "string", "value": "complete"}}));
                }
                _ => {}
            }
        }
    }));
    assert!(loaded.is_ok(), "it was waited for, though it was there");
}

/// Its agent must not go on in a page that nobody has any more.
#[test]
fn a_tile_that_leaves_a_board_in_a_tab_behind_ends_what_waits_in_it() {
    let (host, tab, live, queued) = open();
    let board = tab.key.0.clone();
    host.0.identity.set(easl_desktop::client_link::Identity::claim(None).into()).unwrap();
    let listed = |drawer: &str| -> Vec<BoardObject> {
        serde_json::from_str(&json!([{
            "id": "obj_a", "type": "browser", "frame": {"x": 0, "y": 0, "w": 720, "h": 460}, "z": 0, "rev": 1,
            "props": {"url": "https://example.com/", "drawingMachine": {"id": drawer}},
        }]).to_string()).unwrap()
    };
    let mine = host.0.identity.get().unwrap().id().to_owned();
    host.sync(&board, &listed(&mine), true);
    // The tab behind was read before the board came to the front.
    host.sync(&board, &[], false);
    assert!(!tab.is_closed(), "an old listing closed a page in view");
    host.leave(&board);
    host.sync(&board, &listed(&mine), false);
    assert!(!tab.is_closed());

    go_to(&live, "https://example.com/");
    context(&live, "U");
    let wait = tab.run(command("browser.wait", json!({"selector": "#later"})), None);
    let (waited, ()) = smol::block_on(future::zip(wait, async {
        script(&queued).await;
        host.sync(&board, &listed("another machine's"), false);
    }));
    assert_eq!(waited.unwrap_err().code, "not_found");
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

/// On a Mac a page whose window came back was drawn twice as large for a moment, right after a zoom.
#[test]
fn a_page_that_comes_back_into_view_is_shown_once_it_is_drawn_at_its_own_size() {
    let (_host, tab, live, queued) = open();
    lock(&live.state).window = Some(7);
    lock(&tab.shared.upgrade().unwrap().pages).insert("T".into(), Arc::downgrade(&live));
    go_to(&live, "https://example.com/");
    context(&live, "U");
    let _output = local(&tab);
    tab.settle();
    let seen = live.drawn();
    lock(&tab.show).local = None;
    tab.settle();
    let away = calls(&queued);
    assert!(away.iter().any(|(_, params)| params["bounds"]["windowState"] == "minimized"));
    let _back = local(&tab);
    tab.settle();

    let (turns, size) = (std::cell::RefCell::new(None), std::cell::Cell::new(false));
    let look = smol::block_on(async {
        loop {
            let call = sent(&queued.recv().await.unwrap());
            match call["method"].as_str().unwrap() {
                "Browser.setWindowBounds" => {
                    assert_eq!(call["params"]["bounds"]["windowState"], "normal");
                    draws(&live, 1, "of its window's size");
                    live.page.reply(&call, json!({}));
                    *turns.borrow_mut() = Some(call);
                }
                "Emulation.setVisibleSize" if turns.borrow().is_some() => {
                    assert_eq!(call["params"], json!({"width": 1436, "height": 808}));
                    size.set(true);
                }
                "Runtime.evaluate" => return call,
                _ => {}
            }
        }
    });
    assert!(size.get(), "the page keeps the size of its window");
    draws(&live, 2, "twice as large");
    assert!(live.frame(seen).is_none(), "a page is shown at a wrong size");
    live.page.reply(&look, json!({"result": {"type": "undefined"}}));
    assert!(asked_again(&queued, SOON), "nobody looked at the page once it was right");
    draws(&live, 3, "as it is");
    assert!(live.frame(seen).is_some());
}

/// Out of view its scale went back to 1, and the next look at it waited until it was made anew.
#[test]
fn a_page_out_of_view_stays_as_sharp_as_it_was() {
    let (_host, tab, live, queued) = open();
    let _output = local(&tab);
    tab.settle();
    assert_eq!(live.size(), ([718., 404.], 2.));
    lock(&tab.show).local = None;
    tab.settle();
    let _back = local(&tab);
    calls(&queued);
    tab.settle();
    assert_eq!(live.size(), ([718., 404.], 2.));
    assert!(calls(&queued).iter().all(|(method, _)| method != "Emulation.setDeviceMetricsOverride"));
}

/// Whether the page of `tab` is still there when it is looked after `long` out of view.
fn stays(tab: &Arc<Tab>, long: Duration) -> bool {
    let then = Instant::now().checked_sub(long).unwrap();
    // Nothing else looks after it.
    *lock(&tab.show) = Show { left: Some(then), idle: Instant::now().checked_sub(RELEASE), kept: true, ..Show::default() };
    // A page that stays is looked at again only two minutes later.
    smol::block_on(future::or(tab.clone().keep(), async { Timer::after(Duration::from_secs(3)).await; }));
    tab.live().is_some()
}

#[test]
fn a_half_filled_form_is_there_after_two_minutes_out_of_view() {
    let (_host, tab, _live, _queued) = open();
    assert!(!stays(&tab, RELEASE), "a page that was only looked at takes memory for good");

    for (event, counts) in [
        (json!({"kind": "key", "action": "down", "code": 0, "chars": "a", "plain": "a"}), true),
        (json!({"kind": "key", "action": "up", "code": 0, "chars": "a", "plain": "a"}), false),
        (json!({"kind": "text", "text": "a"}), true),
        (json!({"kind": "command", "name": "paste", "text": "a"}), true),
        (json!({"kind": "command", "name": "selectAll"}), false),
        (json!({"kind": "unmark"}), false),
        (json!({"kind": "focus", "on": true}), false),
    ] {
        let (_host, _tab, live, _queued) = open();
        live.act(&event);
        assert_eq!(live.is_undone(), counts, "{event}");
    }

    let (host, tab, live, _queued) = open();
    live.act(&json!({"kind": "text", "text": "half"}));
    // What was typed is also kept on the way through a sign-in.
    go_to(&live, "https://example.com/code");
    assert!(stays(&tab, RELEASE), "what the user typed is gone");

    // Only so many pages stay.
    let newer: Vec<_> = (0..UNDONE_PAGES).map(|index| {
        let (other, _) = page(&host, None);
        lock(&host.0.pages).insert(index.to_string(), Arc::downgrade(&other));
        other.mark();
        other
    }).collect();
    assert!(!live.is_undone());
    drop(newer);
    assert!(live.is_undone());
}

#[cfg(unix)]
#[test]
fn no_more_pages_stay_when_each_has_opened_a_window() {
    let (host, tab, _live, _queued) = open();
    // The windows left the view a moment after the pages that opened them.
    let hidden = |id: &str, opener: Option<&str>, ago: Duration| {
        let mut live = Arc::into_inner(page(&host, None).0).unwrap();
        live.page.frame = id.into();
        live.opener = opener.map(str::to_owned);
        let (live, tab) = (Arc::new(live), host.0.put(&tab.key.0, id, tile()));
        *lock(&live.tab) = Arc::downgrade(&tab);
        *lock(&tab.live) = Some(live.clone());
        lock(&host.0.pages).insert(id.into(), Arc::downgrade(&live));
        let left = Instant::now().checked_sub(ago);
        *lock(&tab.show) = Show { left, idle: left, kept: true, ..Show::default() };
        live.mark();
        tab
    };
    let tabs: Vec<_> = (0..=UNDONE_PAGES).flat_map(|index| {
        let opener = format!("page {index}");
        [hidden(&opener, None, RELEASE), hidden(&format!("window {index}"), Some(&opener), RELEASE - Duration::from_millis(300))]
    }).collect();
    let _keeps: Vec<_> = tabs.iter().map(|tab| smol::spawn(tab.clone().keep())).collect();
    let there = || tabs.iter().map(|tab| tab.live().is_some()).collect::<Vec<_>>();
    let last = [vec![false; tabs.len() - UNDONE_PAGES], vec![true; UNDONE_PAGES]].concat();
    let end = Instant::now() + Duration::from_secs(20);
    while there() != last && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(there(), last, "those marked last stay, and no others");
}

/// A window that the page of `tab` opened, and its tile.
#[cfg(unix)]
fn window(host: &BrowserHost, tab: &Tab) -> (Arc<Live>, Arc<Tab>, Receiver<web_engine::Queued>) {
    let (window, queued) = page(host, None);
    let mut window = Arc::into_inner(window).unwrap();
    window.page.frame = "W".into();
    window.opener = Some(tab.live().unwrap().page.frame.clone());
    let (window, beside) = (Arc::new(window), host.0.put(&tab.key.0, "obj_b", tile()));
    *lock(&window.tab) = Arc::downgrade(&beside);
    *lock(&beside.live) = Some(window.clone());
    lock(&host.0.pages).insert("window".into(), Arc::downgrade(&window));
    hear(&window, "Runtime.executionContextCreated", json!({"context": {"uniqueId": "C", "name": WORLD, "auxData": {"frameId": "W"}}}));
    (window, beside, queued)
}

#[cfg(unix)]
#[test]
fn a_page_stays_if_it_or_its_window_is_used_while_that_says_whether_it_plays() {
    for its_window in [true, false] {
        let (host, tab, _live, _queued) = open();
        let (window, beside, asked) = window(&host, &tab);
        *lock(&beside.show) = Show { left: Instant::now().checked_sub(3 * RELEASE), idle: Some(Instant::now()), ..Show::default() };
        let answers = smol::spawn({
            let tab = tab.clone();
            async move {
                let call = script(&asked).await;
                if its_window {
                    *lock(&beside.show) = Show::default();
                } else {
                    // It came into view, and left it again.
                    let now = Some(Instant::now());
                    let mut show = lock(&tab.show);
                    (show.left, show.idle) = (now, now);
                }
                window.page.reply(&call, json!({"result": {"type": "boolean", "value": false}}));
                (window, beside)
            }
        });
        assert!(stays(&tab, RELEASE), "its window: {its_window}");
        smol::block_on(answers);
    }
}

#[cfg(unix)]
#[test]
fn a_sign_in_keeps_the_page_that_waits_for_it_and_both_count() {
    let (host, tab, live, _queued) = open();
    let (window, beside, played) = window(&host, &tab);
    let show = |id: &str, page: &Arc<Live>| lock(&host.0.pages).insert(id.into(), Arc::downgrade(page));
    show("opener", &live);

    let used = || smol::block_on(live.others_used()).is_some_and(|at| at.elapsed() < RELEASE);
    let left = |ago| Show { left: Instant::now().checked_sub(ago), idle: Some(Instant::now()), ..Show::default() };
    *lock(&beside.show) = Show::default();
    assert!(used(), "the window is in view");
    *lock(&beside.show) = left(RELEASE / 2);
    assert!(used(), "the window has not been left for long");
    *lock(&beside.show) = left(RELEASE);
    assert!(!used(), "a page that is only kept keeps another one");
    let plays = smol::spawn({
        let window = window.clone();
        async move {
            loop {
                window.page.reply(&script(&played).await, json!({"result": {"type": "boolean", "value": true}}));
            }
        }
    });
    assert!(stays(&beside, 3 * RELEASE));
    assert!(stays(&tab, RELEASE), "the window that still plays lost its page");
    smol::block_on(plays.cancel());

    window.mark();
    live.mark();
    let _newer: Vec<_> = (1..UNDONE_PAGES).map(|index| {
        let (other, _) = page(&host, None);
        show(&index.to_string(), &other);
        other.mark();
        other
    }).collect();
    assert!(!window.is_undone(), "more pages stay than may");
    // The window has closed.
    *lock(&beside.live) = None;
    drop(window);
    assert!(stays(&tab, RELEASE), "what the sign-in was for is gone");
}

#[cfg(unix)]
#[test]
fn a_sign_in_window_that_closes_at_once_has_kept_its_page() {
    let (host, tab, live, _queued) = open();
    lock(&host.0.pages).insert(live.page.frame.clone(), Arc::downgrade(&live));
    let popup = web_engine::Popup::closed(&live.page.frame);
    smol::block_on(host.0.clone().adopt(live.profile.clone(), popup));
    assert!(stays(&tab, RELEASE));
}

#[cfg(unix)]
#[test]
fn a_page_that_the_user_typed_into_does_not_stay_for_good() {
    let (_host, tab, live, _queued) = open();
    live.mark();
    assert!(!stays(&tab, UNDONE));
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
        ("net::ERR_BLOCKED_BY_CLIENT", ELSEWHERE), ("net::ERR_CONNECTION_REFUSED", "connection refused"), ("ERR_NAME_NOT_RESOLVED", "server not found"),
        ("DNS_PROBE_FINISHED_NXDOMAIN", "server not found"),
        ("ERR_CERT_DATE_INVALID", "secure connection failed"), ("ERR_TOO_MANY_REDIRECTS", "too many redirects"), ("", "failed to load"),
    ] {
        assert_eq!(failure_words(code), words);
    }
}

#[test]
fn a_page_of_a_board_on_another_machine_gets_no_file_of_this_one() {
    let asked = |link: easl_desktop::Link, url: &str| {
        let (_host, _tab, live, queued) = open_on(link);
        calls(&queued);
        hear(&live, "Fetch.requestPaused", json!({"requestId": "1", "request": {"url": url}, "frameId": "T", "resourceType": "Document"}));
        calls(&queued).into_iter().map(|(method, _)| method).find(|method| method.starts_with("Fetch.")).unwrap()
    };
    let relay = |target: &str| easl_desktop::Link::Relay(easl_desktop::Relay::command(target).unwrap());
    assert_eq!(asked(relay("a"), "file:///home/ada/report.html"), "Fetch.failRequest");
    assert_eq!(asked(relay("a"), "http://localhost:3000/"), "Fetch.continueRequest");
    #[cfg(unix)]
    assert_eq!(asked(easl_desktop::Link::Socket("/run/easl.sock".into()), "file:///home/ada/report.html"), "Fetch.continueRequest");
}

/// What a page of the web asks for must not become a port of the user's machine that leads to the host.
#[test]
fn only_a_tile_and_the_hosts_own_pages_reach_the_servers_of_a_board_over_ssh() {
    let asked = |link: easl_desktop::Link, main: bool, url: &str, from: &str| {
        let (host, tab, live, queued) = open_on(link);
        tab.synced.store(true, Ordering::Relaxed);
        hear(&live, "Fetch.requestPaused", json!({
            "requestId": "r", "resourceType": if main { "Document" } else { "Fetch" }, "frameId": "T",
            "request": {"url": url, "headers": {"Referer": from}},
        }));
        let at_once = calls(&queued);
        smol::block_on(host.0.ports.stop());
        let answer = smol::block_on(async {
            match at_once.into_iter().next() {
                Some(call) => call,
                None => { let mut call = sent(&queued.recv().await.unwrap()); (call["method"].as_str().unwrap().to_owned(), call["params"].take()) }
            }
        });
        (answer.0, live)
    };
    let ssh = || easl_desktop::Link::Relay(easl_desktop::Relay::ssh("false", "devbox", None).unwrap());
    let own = || easl_desktop::Link::Relay(easl_desktop::Relay::command("a").unwrap());
    let (waits, goes) = ("Fetch.failRequest", "Fetch.continueRequest");
    for (link, main, url, from, answer) in [
        (ssh(), true, "http://localhost:3000/", "", waits),
        (ssh(), false, "http://localhost:8080/api", "http://localhost:3000/", waits),
        (ssh(), false, "http://localhost:8080/api", "https://example.com/", goes),
        (ssh(), false, "http://localhost:8080/api", "", goes),
        (ssh(), true, "https://example.com/", "", goes),
        (ssh(), true, "http://localhost/", "", goes),
        (own(), true, "http://localhost:3000/", "", goes),
    ] {
        assert_eq!(asked(link, main, url, from).0, answer, "{url} from {from:?}");
    }
    let (_, live) = asked(ssh(), true, "http://localhost:3000/", "");
    assert_eq!(live.why("http://localhost:3000/", "ERR_CONNECTION_REFUSED"), "the app quits");
    assert_eq!(live.why("https://example.com/", "ERR_CONNECTION_REFUSED"), "connection refused");

    // The host names a tile that is not on the board.
    let (host, tab, live, _queued) = open_on(ssh());
    smol::block_on(host.0.ports.stop());
    let need = smol::spawn(async move { live.need(3000).await });
    smol::block_on(Timer::after(Duration::from_millis(200)));
    assert!(!need.is_finished(), "a tile that nobody sees gets a port");
    tab.synced.store(true, Ordering::Relaxed);
    assert_eq!(smol::block_on(need).unwrap_err(), "the app quits");
}
