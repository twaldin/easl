use super::tests::{job, next_event, with_page};
use super::*;
use gpui::{KeyUpEvent, NavigationDirection, PlatformInput, Point, Pixels, ScrollSource, point};

fn press(button: MouseButton, position: Point<Pixels>) -> MouseDownEvent {
    MouseDownEvent { button, position, modifiers: Modifiers::default(), click_count: 1, first_mouse: false }
}

fn streamed_scene(popups: &[(&str, f64, &str, &str, &str)]) -> Scene {
    let tile = |id, x, z, by, machine, profile| json!({
        "id": id, "type": "browser", "rev": 1, "z": z,
        "frame": {"x": x, "y": 0, "w": 300, "h": 200},
        "createdBy": {"kind": by, "tile": "obj_agent"},
        "props": {"url": "https://example.test", "drawingMachine": {"id": machine}, "profile": profile}
    });
    let mut objects = vec![
        json!({
            "id": "obj_group", "type": "group", "rev": 1, "z": 0,
            "frame": {"x": -24, "y": -24, "w": 348, "h": 248}, "props": {"members": ["obj_page"]},
        }),
        tile("obj_page", 0., 1, "user", "mch_drawer", "work"),
        tile("obj_other", 2000., 2, "user", "mch_drawer", "work"),
    ];
    for &(id, x, by, machine, profile) in popups {
        objects.push(tile(id, x, objects.len()+1, by, machine, profile));
    }
    Scene::from_snapshot(serde_json::from_str(&json!({
        "board": "brd_page", "root": "/board", "revision": objects.len(), "objects": objects,
    }).to_string()).unwrap())
}

const POPUP: (&str, f64, &str, &str, &str) = ("obj_popup", 324., "user", "mch_drawer", "work");

fn streamed_board(viewer: &mut Viewer) {
    viewer.scene = Some(streamed_scene(&[]));
    viewer.browsers.jobs[0].as_mut().unwrap().drawer = Some("mch_drawer".into());
}

fn streamed_click(viewer: &mut Viewer, cx: &mut Context<Viewer>) {
    let [x, y] = viewer.camera.offset;
    let position = point(px((x+100.) as f32), px((y+100.) as f32));
    assert!(viewer.browser_press(&press(MouseButton::Left, position)));
    assert!(viewer.browser_release(&MouseUpEvent {
        position, button: MouseButton::Left, modifiers: Modifiers::default(), click_count: 1,
    }, cx));
}

#[test]
fn a_streamed_click_reveals_its_popup_with_the_least_pan_and_returns_when_it_closes() {
    with_page(|cx, handle, _| {
        handle.update(cx, |viewer, window, cx| {
            streamed_board(viewer);
            viewer.entered_group = Some("obj_group".into());
            let view = viewer.viewport(window);
            viewer.camera.offset = [view.right()-160., view.y+30.];
            let before = viewer.camera.offset;
            streamed_click(viewer, cx);
            viewer.install(streamed_scene(&[POPUP]), view);
            assert_eq!(viewer.selection.single(), Some("obj_popup"));
            assert!(viewer.entered_group.is_none(), "the popup is outside the old group");
            assert_eq!(viewer.camera.zoom(), 1.);
            let shown = viewer.camera.screen_frame(viewer.scene.as_ref().unwrap().object("obj_popup").unwrap().frame);
            assert_eq!(shown.right(), view.right()-24.);
            assert_eq!(viewer.camera.offset[1], before[1]);
            viewer.install(streamed_scene(&[]), view);
            assert_eq!(viewer.selection.single(), Some("obj_page"));
            let shown = viewer.camera.screen_frame(viewer.scene.as_ref().unwrap().object("obj_page").unwrap().frame);
            assert!(view.contains([shown.x, shown.y]));
        }).unwrap();
    });
}

#[test]
fn one_streamed_key_selects_just_one_popup_and_a_visible_popup_does_not_pan() {
    with_page(|cx, handle, events| {
        handle.update(cx, |viewer, _, cx| {
            streamed_board(viewer);
            // WebKit may use the left side. Both pages fit without panning in this view.
            let popup = ("obj_popup", -324., "user", "mch_drawer", "work");
            viewer.camera.offset = [360., 32.];
            let before = viewer.camera.offset;
            let view = Frame { x: 0., y: 0., w: 900., h: 600. };
            let key = KeyDownEvent { native_key_code: None, keystroke: Keystroke::parse("enter").unwrap(),
                is_held: false, prefer_character_input: false };
            viewer.browser_page_key(1, &key, false, cx);
            assert_eq!(next_event(&events)["action"], "down");
            viewer.install(streamed_scene(&[popup]), view);
            assert_eq!(viewer.selection.single(), Some("obj_popup"));
            let release = next_event(&events);
            assert_eq!(release["action"], "up", "the opener lost the Enter release");
            assert_eq!(release["code"], 36);
            assert_eq!(next_event(&events), json!({"kind":"focus", "on":false}));
            assert_eq!(viewer.camera.offset, before);
            let another = ("obj_later", 324., "user", "mch_drawer", "work");
            viewer.selection.select("obj_page");
            viewer.install(streamed_scene(&[popup, another]), view);
            assert_eq!(viewer.selection.single(), Some("obj_page"), "one key revealed two tiles");
            viewer.selection.select("obj_other");
            viewer.install(streamed_scene(&[another]), view);
            assert_eq!(viewer.selection.single(), Some("obj_other"), "a popup that wasn't selected stole the view");
            assert_eq!(viewer.camera.offset, before);
        }).unwrap();
    });
}

#[test]
fn a_streamed_popup_does_not_steal_an_unrelated_view() {
    for (tile, clicked, moved) in [
        (POPUP, false, false),
        (POPUP, true, true),
        (("obj_agent_page", 324., "agent", "mch_drawer", "work"), true, false),
        (("obj_wrong_drawer", 324., "user", "mch_elsewhere", "work"), true, false),
        (("obj_wrong_profile", 324., "user", "mch_drawer", "other"), true, false),
        (("obj_other_popup", 2324., "user", "mch_drawer", "work"), true, false),
        (("obj_far_browser", -9000., "user", "mch_drawer", "work"), true, false),
    ] {
        with_page(move |cx, handle, _| {
            handle.update(cx, |viewer, window, cx| {
                streamed_board(viewer);
                viewer.camera.offset = [24., 32.];
                if clicked { streamed_click(viewer, cx); }
                if moved {
                    let before = viewer.camera.offset;
                    viewer.camera.pan([20., 0.]);
                    viewer.reveal_browser(window, cx);
                    viewer.camera.offset = before;
                }
                let before = viewer.camera.offset;
                viewer.install(streamed_scene(&[tile]), viewer.viewport(window));
                assert_eq!(viewer.selection.single(), Some("obj_page"), "unexpected reveal: {tile:?}, clicked={clicked}, moved={moved}");
                assert_eq!(viewer.camera.offset, before);
            }).unwrap();
        });
    }
}

#[test]
fn a_streamed_press_expires_and_local_presses_leave_revealing_to_the_drawer() {
    with_page(|cx, handle, _| {
        handle.update(cx, |viewer, window, cx| {
            streamed_board(viewer);
            viewer.camera.offset = [24., 32.];
            let view = viewer.viewport(window);
            streamed_click(viewer, cx);
            viewer.browsers.popup_press.as_mut().unwrap().at -= POPUP_WINDOW;
            viewer.install(streamed_scene(&[POPUP]), view);
            assert_eq!(viewer.selection.single(), Some("obj_page"));

            viewer.install(streamed_scene(&[]), view);
            viewer.browsers.jobs[OWN] = viewer.browsers.jobs[0].take();
            streamed_click(viewer, cx);
            viewer.install(streamed_scene(&[POPUP]), view);
            assert_eq!(viewer.selection.single(), Some("obj_page"), "the viewer handled the local drawer's popup");
        }).unwrap();
    });
}

#[test]
fn a_modified_streamed_click_can_open_a_tab_aside_without_foregrounding_it() {
    with_page(|cx, handle, _| {
        handle.update(cx, |viewer, window, cx| {
            streamed_board(viewer);
            viewer.camera.offset = [24., 32.];
            streamed_click(viewer, cx);
            let position = point(px(124.), px(132.));
            let modifiers = Modifiers { control: true, ..Default::default() };
            assert!(viewer.browser_press(&MouseDownEvent { modifiers, ..press(MouseButton::Left, position) }));
            assert!(viewer.browser_release(&MouseUpEvent {
                position, modifiers, button: MouseButton::Left, click_count: 1,
            }, cx));
            viewer.install(streamed_scene(&[POPUP]), viewer.viewport(window));
            assert_eq!(viewer.selection.single(), Some("obj_page"));
            assert_eq!(viewer.camera.offset, [24., 32.]);
        }).unwrap();
    });
}

#[test]
fn browser_horizontal_wheel_and_native_swipe_are_not_history_navigation() {
    with_page(|cx, handle, events| {
        let at = point(px(120.), px(100.));
        let window: gpui::AnyWindowHandle = handle.into();
        for focused in [false, true] {
            let offset = handle.update(cx, |viewer, _, _| {
                viewer.browsers.typing = focused.then_some(1);
                viewer.camera.offset
            }).unwrap();
            window.update(cx, |_, window, cx| {
                window.draw(cx).clear(cx);
                // GPUI exposes a native swipe as Navigate, without a finger count.
                for direction in [NavigationDirection::Back, NavigationDirection::Forward] {
                    window.dispatch_event(PlatformInput::MouseDown(press(MouseButton::Navigate(direction), at)), cx);
                }
                for (touch_phase, dx) in [(TouchPhase::Started, 8.), (TouchPhase::Moved, 6.), (TouchPhase::Ended, 0.)] {
                    window.dispatch_event(PlatformInput::Scroll(ScrollEvent {
                        position: at, delta: ScrollDelta::Pixels(point(px(dx), px(0.))), touch_phase,
                        source: ScrollSource::Touch,
                        ..Default::default()
                    }), cx);
                }
            }).unwrap();
            handle.update(cx, |viewer, _, _| {
                for direction in [NavigationDirection::Back, NavigationDirection::Forward] {
                    assert!(!viewer.browser_press(&press(MouseButton::Navigate(direction), at)));
                }
                for (dx, phase) in [(8., 1), (6., 4), (0., 8)] {
                    let event = next_event(&events);
                    assert_eq!(event["kind"], "scroll");
                    assert_eq!(event["dx"], dx);
                    assert_eq!(event["dy"], 0.);
                    assert_eq!(event["phase"], phase);
                }
                assert!(events.is_empty());
                assert_eq!(viewer.camera.offset, offset);
                assert_eq!(viewer.browsers.typing_ticket(viewer.selection.single()), focused.then_some(1));
            }).unwrap();
        }
    });
}

#[test]
fn browser_decline_pans_each_sample_once_including_the_final_momentum_delta() {
    use TouchPhase::*;

    with_page(|cx, handle, events| {
        handle.update(cx, |viewer, window, cx| {
            let mut previous = None;
            for (axis, decline_before_end) in [([1., 0.], true), ([0., 1.], false)] {
                let viewport = viewer.viewport(window);
                let offset = viewer.camera.offset;
                let mut gesture = 0;
                for (i, (phase, distance, wire)) in [
                    (Started, 0., &[][..]),
                    (Moved, 8., &[(8., 1, 0)][..]),
                    (Moved, 6., &[(6., 4, 0)][..]),
                    (Ended, 2., &[(2., 4, 0), (0., 8, 0)][..]),
                    (Moved, 4., &[(4., 0, 1)][..]),
                    (Moved, 3., &[(3., 0, 4)][..]),
                    (Ended, 1., &[(1., 0, 4), (0., 0, 8)][..]),
                ].into_iter().enumerate() {
                    let scroll = ScrollEvent {
                        position: if i == 0 { point(px(120.), px(100.)) } else { point(px(350.), px(100.)) },
                        delta: ScrollDelta::Pixels(point(px(axis[0] * distance), px(axis[1] * distance))),
                        touch_phase: phase,
                        source: ScrollSource::Touch,
                        ..Default::default()
                    };
                    let filled = phase == Ended && (!decline_before_end || i <= 4);
                    if filled {
                        let input = viewer.browsers.jobs[0].as_ref().unwrap().input.as_ref().unwrap();
                        for _ in 1..input.capacity().unwrap() {
                            input.try_send(Input::Event(json!({"kind":"mouse", "action":"move"}))).unwrap();
                        }
                    }
                    assert!(viewer.content_scroll(&scroll, false, viewport, cx));
                    if !decline_before_end || i <= 4 {
                        let pair = if filled {
                            for _ in 1..events.capacity().unwrap() {
                                assert_eq!(next_event(&events)["action"], "move");
                            }
                            let Input::ScrollEnd(pair) = events.try_recv().unwrap() else {
                                panic!("final motion and end did not fit in the last queue slot");
                            };
                            Some(pair)
                        } else {
                            None
                        };
                        let mut pair = pair.into_iter().flatten();
                        for &(delta, phase, momentum) in wire {
                            let event = pair.next().unwrap_or_else(|| next_event(&events));
                            if gesture == 0 {
                                gesture = event["gesture"].as_u64().unwrap();
                                if let Some(previous) = previous {
                                    viewer.browser_output(0, Output::ScrollUnhandled(previous), window, cx);
                                }
                            }
                            assert_eq!(event["gesture"], gesture);
                            assert_eq!(event["dx"], f64::from(axis[0] * delta));
                            assert_eq!(event["dy"], f64::from(axis[1] * delta));
                            assert_eq!(event["phase"], phase);
                            assert_eq!(event["momentum"], momentum);
                        }
                        assert_eq!(viewer.camera.offset, offset, "panned before page declined");
                    }
                    if (decline_before_end && i == 4) || (!decline_before_end && i == 6) {
                        viewer.browser_output(0, Output::ScrollUnhandled(gesture), window, cx);
                        let distance = if decline_before_end { 20. } else { 24. };
                        assert_eq!(viewer.camera.offset, [offset[0] + f64::from(axis[0]) * distance,
                            offset[1] + f64::from(axis[1]) * distance]);
                    }
                    assert!(events.is_empty());
                }
                let end = [offset[0] + 24. * f64::from(axis[0]), offset[1] + 24. * f64::from(axis[1])];
                viewer.browser_output(0, Output::ScrollUnhandled(gesture), window, cx);
                assert_eq!(viewer.camera.offset, end);
                assert!(viewer.content_scroll(&ScrollEvent {
                    touch_phase: Cancelled, ..Default::default()
                }, false, viewport, cx));
                viewer.browser_output(0, Output::ScrollUnhandled(gesture), window, cx);
                assert_eq!(viewer.camera.offset, end);
                assert!(events.is_empty());
                previous = Some(gesture);
            }
        }).unwrap();
    });
}

#[test]
fn browser_zero_delta_end_and_cancel_survive_the_last_queue_slot() {
    use TouchPhase::*;

    for (momentum, phase, terminal) in [
        (false, Ended, (8, 0)),
        (true, Ended, (0, 8)),
        (false, Cancelled, (16, 0)),
        (true, Cancelled, (0, 16)),
    ] {
        for full in [false, true] {
            let mut browsers = Browsers::default();
            let (job, events) = job(1, "obj_page", 1);
            browsers.jobs[0] = Some(job);
            let mut wheel = Wheel::new(1, [10., 20.], None, false, true, true);
            let mut scroll = ScrollEvent {
                touch_phase: Started,
                delta: ScrollDelta::Pixels(point(px(0.), px(8.))),
                ..Default::default()
            };
            browsers.wheel(&mut wheel, &scroll);
            assert_eq!(next_event(&events)["phase"], 1);
            if momentum {
                scroll.touch_phase = Ended;
                scroll.delta = ScrollDelta::Pixels(point(px(0.), px(0.)));
                browsers.wheel(&mut wheel, &scroll);
                assert_eq!(next_event(&events)["phase"], 8);
                scroll.touch_phase = Moved;
                scroll.delta = ScrollDelta::Pixels(point(px(0.), px(4.)));
                browsers.wheel(&mut wheel, &scroll);
                assert_eq!(next_event(&events)["momentum"], 1);
            }
            if full {
                assert!(browsers.send(1, json!({"kind":"mouse", "action":"move"})));
            }
            if phase == Cancelled {
                browsers.cancel_wheel(wheel);
            } else {
                scroll.touch_phase = Ended;
                scroll.delta = ScrollDelta::Pixels(point(px(0.), px(0.)));
                browsers.wheel(&mut wheel, &scroll);
            }
            if full {
                assert!(events.is_closed(), "an undeliverable end left the host stream open");
            } else {
                let event = next_event(&events);
                assert_eq!(event["dx"], 0.);
                assert_eq!(event["dy"], 0.);
                assert_eq!((event["phase"].as_i64().unwrap(), event["momentum"].as_i64().unwrap()), terminal);
                assert!(events.is_empty() && !events.is_closed());
            }
        }
    }
}

#[test]
fn browser_space_drag_and_typing_keep_their_key_down_owner() {
    with_page(|cx, handle, first| {
        let start = point(px(120.), px(100.));
        let finish = point(px(130.), px(105.));
        let modifiers = Modifiers::default();
        let space = KeyDownEvent { native_key_code: None, keystroke: Keystroke::parse("space").unwrap(), is_held: false, prefer_character_input: false };
        let second = handle.update(cx, |viewer, _, _| {
            viewer.browsers.typing = None;
            let objects = [("obj_page", 0), ("obj_other", 330)].map(|(id, x)| json!({
                "id":id, "type":"browser", "rev":1, "z":x,
                "frame":{"x":x, "y":0, "w":300, "h":200}, "props":{}
            }));
            viewer.scene = Some(Scene::from_snapshot(serde_json::from_str(&json!({
                "board":"brd_page", "root":"/board", "revision":1, "objects":objects
            }).to_string()).unwrap()));
            let (mut second, events) = job(2, "obj_other", 8);
            let picture = viewer.browsers.jobs[0].as_ref().unwrap().picture.as_ref().unwrap();
            second.picture = Some(Picture { image: picture.image.clone(), size: picture.size, painted: picture.painted.clone() });
            viewer.browsers.jobs[1] = Some(second);
            events
        }).unwrap();
        let window: gpui::AnyWindowHandle = handle.into();
        window.update(cx, |_, window, cx| {
            window.draw(cx).clear(cx);
            for event in [
                PlatformInput::KeyDown(space.clone()),
                PlatformInput::MouseDown(press(MouseButton::Left, start)),
                PlatformInput::MouseMove(MouseMoveEvent { position: finish, pressed_button: Some(MouseButton::Left), modifiers }),
                PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position: finish, modifiers, click_count: 1 }),
                PlatformInput::KeyUp(KeyUpEvent { native_key_code: None, keystroke: space.keystroke.clone() }),
            ] {
                window.dispatch_event(event, cx);
            }
        }).unwrap();
        handle.update(cx, |viewer, window, cx| {
            assert_eq!(viewer.camera.offset, [10., 5.]);
            assert!(!viewer.space_down && first.is_empty() && second.is_empty());

            for (at, expected, old, events) in [(start, 1, &second, &first), (point(px(460.), px(100.)), 2, &first, &second)] {
                viewer.press_board(&press(MouseButton::Left, at), xy(at), window, cx);
                assert_eq!(next_event(events)["action"], "down");
                assert_eq!(next_event(events), json!({"kind":"focus", "on":true}));
                viewer.release_drag(&MouseUpEvent { button: MouseButton::Left, position: at, modifiers, click_count: 1 }, window, cx);
                assert_eq!(next_event(events)["action"], "up");
                if expected == 2 {
                    assert_eq!(next_event(old), json!({"kind":"focus", "on":false}));
                }
                let ticket = viewer.browsers.typing_ticket(viewer.selection.single()).unwrap();
                assert_eq!(ticket, expected);
                if expected == 2 {
                    viewer.browser_page_key(ticket, &space, true, cx);
                    viewer.browser_key_up(&space.keystroke, window, cx);
                    assert!(events.is_empty(), "tile B received Space without owning the press");
                    assert!(old.is_empty(), "tile A had already released Space on blur");
                }
                // The headless platform never marks its window active. Route from the selected page ticket.
                for (stroke, code) in [(space.clone(), 49), (KeyDownEvent {
                    native_key_code: None,
                    keystroke: Keystroke::parse("alt-left").unwrap(), ..space.clone()
                }, 123)] {
                    viewer.browser_page_key(ticket, &stroke, false, cx);
                    let down = next_event(events);
                    assert_eq!(down["action"], "down");
                    assert_eq!(down["code"], code);
                    assert!(!viewer.space_down);
                    if code == 49 {
                        viewer.browser_page_key(ticket, &stroke, true, cx);
                        assert_eq!(next_event(events)["repeat"], true);
                        viewer.browser_key_up(&stroke.keystroke, window, cx);
                    } else {
                        assert_eq!(down["mods"], 1 << 19);
                        viewer.browsers.fallback_release(Some(ticket), &stroke.keystroke.key);
                    }
                    let up = next_event(events);
                    assert_eq!(up["action"], "up");
                    assert_eq!(up["code"], code);
                    assert!(old.is_empty());
                }
                if expected == 1 {
                    viewer.browser_page_key(ticket, &space, false, cx);
                    let down = next_event(events);
                    assert_eq!(down["action"], "down");
                    assert_eq!(down["code"], 49);
                    assert_eq!(down["repeat"], false);
                }
            }
        }).unwrap();
    });
}
