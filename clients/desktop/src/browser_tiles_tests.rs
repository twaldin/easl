use super::tests::{job, next_event, with_page};
use super::*;
use gpui::{KeyUpEvent, NavigationDirection, PlatformInput, Point, Pixels, ScrollSource, point};

fn press(button: MouseButton, position: Point<Pixels>) -> MouseDownEvent {
    MouseDownEvent { button, position, modifiers: Modifiers::default(), click_count: 1, first_mouse: false }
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

/// The page of `with_page`, how its tile shows it, and a picture that its host sends with what hears that it was painted.
fn seen(viewer: &Viewer) -> (BoardObject, Look) {
    let object = viewer.scene.as_ref().unwrap().object("obj_page").unwrap().clone();
    let look = Look::of(&object, [viewer.camera.screen_frame(object.frame); 2], 1., 1.);
    (object, look)
}

fn picture() -> (Picture, Receiver<bool>) {
    let (painted, heard) = channel::bounded(1);
    let image = Arc::new(RenderImage::new([image::Frame::new(image::RgbaImage::new(8, 8))]));
    (Picture { image, size: [8.; 2], painted }, heard)
}

#[test]
fn a_tile_that_comes_back_has_its_page_at_once() {
    with_page(|cx, handle, events| {
        handle.update(cx, |viewer, window, cx| {
            let (object, look) = seen(viewer);
            viewer.browsers.visible("brd_page", &[], None, window, cx);
            assert!(!events.is_closed(), "the way to the page is given up at once");
            assert_eq!(next_event(&events), json!({"kind":"focus", "on":false}), "the page keeps the keys");
            assert!(!viewer.browsers.send(1, json!({"kind":"text", "text":"a"})), "a page out of view takes input");

            // Its host hears nothing of the one picture that comes, and so sends no other.
            let (newest, painted) = picture();
            let image = newest.image.clone();
            viewer.browser_output(0, Output::Picture(newest), window, cx);
            let opened = viewer.browsers.next;
            viewer.browsers.visible("brd_page", &[(&object, look)], None, window, cx);
            assert!(painted.is_empty() && !painted.is_closed());
            assert!(Arc::ptr_eq(viewer.browsers.still(&object).unwrap(), &image), "the tile shows an older picture");
            assert_eq!(viewer.browsers.next, opened, "the page has a second stream");
            assert!(viewer.browsers.send(1, json!({"kind":"text", "text":"a"})), "the page takes no input");

            // Another board shows, and this one again.
            viewer.browsers.sync(Some((7, 1)), window);
            assert!(!events.is_closed());
            viewer.browsers.visible("brd_page", &[(&object, look)], None, window, cx);
            assert_eq!(viewer.browsers.next, opened);
            // Its host closed the board and opened it anew.
            viewer.browsers.sync(Some((7, 2)), window);
            assert!(events.is_closed());
        }).unwrap();
    });
}

#[test]
fn a_stream_that_nobody_comes_back_to_ends_and_its_end_is_no_failure() {
    with_page(|cx, handle, events| {
        handle.update(cx, |viewer, window, cx| {
            let (object, look) = seen(viewer);
            viewer.browsers.visible("brd_page", &[], None, window, cx);
            viewer.browsers.jobs[0].as_mut().unwrap().left = Instant::now().checked_sub(STAYS);
            viewer.browsers.rest(window, cx);
            assert!(events.is_closed(), "the connection stays for good");
            assert!(viewer.browsers.last(&object).is_some(), "the tile comes back empty");

            // One that its host ended out of view opens again.
            let Opening { input: _input, .. } = viewer.browsers.occupy(1, &object);
            viewer.browsers.jobs[1].as_mut().unwrap().picture = Some(picture().0);
            assert!(viewer.browsers.jobs[1].as_ref().unwrap().failed(), "the tile does not say that its page never came");
            viewer.browsers.visible("brd_page", &[], None, window, cx);
            assert!(!viewer.browsers.jobs[1].as_ref().unwrap().failed());
            viewer.browsers.visible("brd_page", &[(&object, look)], None, window, cx);
            assert!(!viewer.browsers.jobs[1].as_ref().unwrap().failed(), "the tile says that its page failed");
            viewer.browser_output(1, Output::Page(PageState::default()), window, cx);
            assert!(viewer.browsers.jobs[1].as_ref().unwrap().failed());
        }).unwrap();
    });
}

#[test]
fn every_tile_in_view_has_a_turn_and_the_selected_one_its_page() {
    with_page(|cx, handle, _events| {
        handle.update(cx, |viewer, window, cx| {
            let tiles: Vec<BoardObject> = (0..OPEN + 4).map(|index| serde_json::from_str(&json!({
                "id": format!("obj_{index}"), "type": "browser", "rev": 1, "z": index,
                "frame": {"x": 0, "y": 0, "w": 300, "h": 200}, "props": {},
            }).to_string()).unwrap()).collect();
            let look = seen(viewer).1;
            viewer.browsers.typing = None;
            let all: Vec<_> = tiles[..=OPEN].iter().map(|tile| (tile, look)).collect();
            let mut inputs = Vec::new();
            for (slot, tile) in tiles[..OPEN].iter().enumerate() {
                inputs.push(viewer.browsers.occupy(slot, tile).input);
                viewer.browsers.jobs[slot].as_mut().unwrap().picture = Some(picture().0);
                viewer.browsers.opened.insert(tile.id.clone());
            }
            viewer.browsers.link = Some(easl_desktop::Link::Socket("/dev/null".into()));
            let mut shows = |viewer: &mut Viewer, visible: &[(&BoardObject, Look)], selected: Option<&str>| {
                viewer.browsers.visible("brd_page", visible, selected, window, cx);
                let mut open: Vec<_> = viewer.browsers.jobs[..STREAMS].iter().flatten().filter(|job| job.input.is_some())
                    .map(|job| job.id.as_bytes()[4] - b'0').collect();
                open.sort_unstable();
                open
            };
            let ended = |viewer: &mut Viewer| {
                for job in viewer.browsers.jobs.iter_mut().filter(|job| job.as_ref().is_some_and(|job| job.input.is_none())) {
                    *job = None;
                }
            };
            // The last tile showed nothing yet, and the first one goes on with its picture.
            assert_eq!(shows(viewer, &all, None), [1, 2, 3, 4, 5, 6]);
            assert!(viewer.browsers.last(&tiles[0]).is_some());
            assert_eq!(shows(viewer, &all, None), [1, 2, 3, 4, 5, 6], "tiles in view go on taking turns");
            assert_eq!(shows(viewer, &all, Some("obj_0")), [0, 2, 3, 4, 5, 6], "the user clicks a picture");
            ended(viewer);
            // The tile that left the view makes room, not one in view.
            let without = [&all[..5], &all[6..]].concat();
            assert_eq!(shows(viewer, &[&without[..], &[(&tiles[7], look)]].concat(), None), [0, 2, 3, 4, 6, 7]);
            // The second of two new ones waits until a stream has ended, and until then nobody loses theirs for it.
            let new = [&without[..], &[(&tiles[7], look), (&tiles[8], look), (&tiles[9], look)]].concat();
            assert_eq!(shows(viewer, &new, None), [0, 3, 4, 6, 7, 9]);
            assert_eq!(shows(viewer, &new, None), [0, 3, 4, 6, 7, 9]);
            ended(viewer);
            assert_eq!(shows(viewer, &new, None), [0, 4, 6, 7, 8, 9]);
        }).unwrap();
    });
}
