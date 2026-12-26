use super::*;
use crate::viewer::browser_tiles::tests::with_page;
use easl_desktop::browser_surface::Output;
use gpui::{EntityInputHandler, KeyUpEvent, Modifiers, PlatformInput, point, px};

fn open(viewer: &mut Viewer, kind: DialogKind, window: &mut Window, cx: &mut Context<Viewer>) {
    viewer.browser_output(0, Output::Dialog(Dialog {
        id: "dlg_test".into(), origin: "https://example.test".into(), message: "A page asked.".into(), kind,
    }), window, cx);
}

fn stroke(window: &mut Window, cx: &mut gpui::App, key: &'static str) {
    let keystroke = Keystroke::parse(key).unwrap();
    assert!(window.dispatch_keystroke(keystroke.clone(), cx), "dialog did not handle {key}");
    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { native_key_code: None, keystroke }), cx);
}

fn click(window: &mut Window, cx: &mut gpui::App, x: f32, y: f32, count: usize) {
    let position = point(window.viewport_size().width / 2. + px(x), px(y));
    click_at(window, cx, position, count);
}

fn click_at(window: &mut Window, cx: &mut gpui::App, position: gpui::Point<gpui::Pixels>, count: usize) {
    window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
        button: MouseButton::Left, position,
        modifiers: Modifiers::default(), click_count: count, first_mouse: false,
    }), cx);
}

#[test]
fn login_focus_ime_editing_and_retry_do_not_disclose_the_password() {
    with_page(|cx, handle, events| {
        let any: gpui::AnyWindowHandle = handle.into();
        handle.update(cx, |viewer, window, cx| {
            open(viewer, DialogKind::Login("initial".into()), window, cx);
            assert_eq!(viewer.browsers.dialog().unwrap().prompt().unwrap().input.text(), "initial");
        }).unwrap();
        any.update(cx, |_, window, cx| {
            window.draw(cx).clear(cx);
            stroke(window, cx, "tab");
        }).unwrap();
        handle.update(cx, |viewer, window, cx| {
            assert!(viewer.browsers.dialog().unwrap().prompt().unwrap().secret);
            viewer.replace_text_in_range(None, "p🦀", window, cx);
            viewer.replace_and_mark_text_in_range(None, "画", None, window, cx);
            let mut range = None;
            assert_eq!(viewer.text_for_range(0..4, &mut range, window, cx).as_deref(), Some("••••"));
            assert_eq!(range, Some(0..4));
            viewer.replace_text_in_range(None, "画", window, cx);
        }).unwrap();
        any.update(cx, |_, window, cx| {
            window.draw(cx).clear(cx);
            for key in ["ctrl-a", "ctrl-c", "ctrl-x"] { stroke(window, cx, key); }
        }).unwrap();
        handle.update(cx, |viewer, _, _| {
            assert_eq!(viewer.browsers.dialog().unwrap().prompt().unwrap().input.selected(), "p🦀画");
        }).unwrap();
        any.update(cx, |_, window, cx| stroke(window, cx, "ctrl-v")).unwrap();
        handle.update(cx, |viewer, _, _| {
            let prompt = viewer.browsers.dialog().unwrap().prompt().unwrap();
            let (session, id) = (prompt.session, prompt.secret_paste.expect("password did not request a paste"));
            assert!(viewer.browser_secret_paste(session, id, Ok(Some(Secret::new("a🦀bc".into())))));
        }).unwrap();
        any.update(cx, |_, window, cx| {
            for key in ["left", "backspace", "delete", "shift-tab"] { stroke(window, cx, key); }
        }).unwrap();
        handle.update(cx, |viewer, window, cx| {
            assert!(!viewer.browsers.dialog().unwrap().prompt().unwrap().secret);
            viewer.replace_text_in_range(None, "-user", window, cx);
        }).unwrap();
        any.update(cx, |_, window, cx| {
            window.draw(cx).clear(cx);
            click(window, cx, 0., 218., 1);
        }).unwrap();
        handle.update(cx, |viewer, window, cx| {
            let field = viewer.browsers.dialog().unwrap().prompt().unwrap();
            assert!(field.secret, "click did not focus Password");
            assert_eq!(field.input.text(), "a🦀");
            viewer.replace_text_in_range(None, &"x".repeat(PROMPT_BYTES), window, cx);
            assert!(viewer.browsers.dialog().unwrap().limit_feedback().is_some());
        }).unwrap();
        any.update(cx, |_, window, cx| {
            stroke(window, cx, "enter");
            assert!(events.is_empty());
            stroke(window, cx, "backspace");
            stroke(window, cx, "enter");
        }).unwrap();
        let Input::Answer(Answer { value: AnswerValue::Login { user, password }, .. }) = events.try_recv().unwrap() else { panic!("missing login answer") };
        assert_eq!(user, "initial-user");
        assert_eq!(password.as_str(), "a");
        handle.update(cx, |viewer, window, cx| {
            viewer.browser_dialog_answered(1, "dlg_test", AnswerOutcome::InvalidParams, window, cx);
            let dialog = viewer.browsers.dialog().unwrap();
            assert!(dialog.rejected);
            assert!(dialog.prompt().unwrap().input.text().is_empty());
            viewer.replace_text_in_range(None, "discard this", window, cx);
        }).unwrap();
        any.update(cx, |_, window, cx| stroke(window, cx, "escape")).unwrap();
        assert!(matches!(events.try_recv(), Ok(Input::Answer(Answer { value: AnswerValue::Cancel, .. }))));
        handle.update(cx, |viewer, window, cx| {
            viewer.browser_dialog_answered(1, "dlg_test", AnswerOutcome::Accepted, window, cx);
            assert!(viewer.browsers.dialog().is_none());
            open(viewer, DialogKind::Login("mouse-user".into()), window, cx);
        }).unwrap();
        any.update(cx, |_, window, cx| {
            window.draw(cx).clear(cx);
            click(window, cx, 185., 250., 1);
        }).unwrap();
        assert!(matches!(events.try_recv(), Ok(Input::Answer(Answer { value: AnswerValue::Login { user, password }, .. }))
            if user == "mouse-user" && password.as_str().is_empty()));
        handle.update(cx, |viewer, window, cx| {
            viewer.browser_dialog_answered(1, "dlg_test", AnswerOutcome::Accepted, window, cx);
            open(viewer, DialogKind::Login("don't send".into()), window, cx);
        }).unwrap();
        any.update(cx, |_, window, cx| {
            window.draw(cx).clear(cx);
            click(window, cx, 110., 250., 1);
        }).unwrap();
        assert!(matches!(events.try_recv(), Ok(Input::Answer(Answer { value: AnswerValue::Cancel, .. }))));
    });
}

#[test]
fn select_skips_disabled_options_and_group_titles_and_picks_with_one_click() {
    with_page(|cx, handle, events| {
        let any: gpui::AnyWindowHandle = handle.into();
        let chosen = |viewer: &Viewer| {
            let PageKind::Select(select) = &viewer.browsers.dialog().unwrap().kind else { panic!("missing select") };
            select.value()
        };
        handle.update(cx, |viewer, window, cx| {
            open(viewer, DialogKind::Select(SelectMenu {
                choices: (0..25).map(|i| format!("Option {i}")).collect(), selected: Some(8),
                groups: vec![(7, 12, "Group".into())], disabled: vec![7], ..Default::default()
            }), window, cx);
            assert_eq!(chosen(viewer), Some(8));
        }).unwrap();
        for (key, expected) in [("up", 6), ("down", 8), ("home", 0), ("end", 24), ("pageup", 16), ("pagedown", 24)] {
            any.update(cx, |_, window, cx| {
                window.draw(cx).clear(cx);
                stroke(window, cx, key);
            }).unwrap();
            handle.update(cx, |viewer, _, _| assert_eq!(chosen(viewer), Some(expected))).unwrap();
        }
        any.update(cx, |_, window, cx| stroke(window, cx, "enter")).unwrap();
        assert!(matches!(events.try_recv(), Ok(Input::Answer(Answer { value: AnswerValue::Choice(24), .. }))));
        let menu = || DialogKind::Select(SelectMenu {
            choices: vec!["Alpha".into(), "Beta".into(), "Gamma".into()], selected: Some(0), disabled: vec![2],
            anchor: Some([40, 30, 130, 24]), ..Default::default()
        });
        let second = handle.update(cx, |viewer, window, cx| {
            assert!(viewer.browsers.dialog().is_none(), "Enter left the menu open");
            open(viewer, menu(), window, cx);
            let tile = viewer.scene.as_ref().unwrap().object("obj_page").unwrap();
            let frame = viewer.camera.screen_frame(tile.frame);
            let body = super::super::browser_tiles::body(frame, 1.).unwrap();
            point(px((body.x + 54.) as f32), px((body.y + 100.) as f32))
        }).unwrap();
        any.update(cx, |_, window, cx| {
            window.draw(cx).clear(cx);
            stroke(window, cx, "b");
            stroke(window, cx, "down");
        }).unwrap();
        handle.update(cx, |viewer, _, _| assert_eq!(chosen(viewer), Some(1))).unwrap();
        any.update(cx, |_, window, cx| click_at(window, cx, point(px(1.), px(1.)), 1)).unwrap();
        assert!(matches!(events.try_recv(), Ok(Input::Answer(Answer { value: AnswerValue::Cancel, .. }))));
        handle.update(cx, |viewer, window, cx| open(viewer, menu(), window, cx)).unwrap();
        any.update(cx, |_, window, cx| {
            window.draw(cx).clear(cx);
            click_at(window, cx, second, 1);
        }).unwrap();
        assert!(matches!(events.try_recv(), Ok(Input::Answer(Answer { value: AnswerValue::Choice(1), .. }))));
        handle.update(cx, |viewer, window, cx| open(viewer, DialogKind::Select(SelectMenu::default()), window, cx)).unwrap();
        any.update(cx, |_, window, cx| {
            window.draw(cx).clear(cx);
            stroke(window, cx, "enter");
            assert!(events.is_empty());
            stroke(window, cx, "escape");
        }).unwrap();
        assert!(matches!(events.try_recv(), Ok(Input::Answer(Answer { value: AnswerValue::Cancel, .. }))));
    });
}

#[test]
fn select_flips_above_a_field_at_the_bottom_and_clamps_to_the_window() {
    let field = Frame { x: 210., y: 196., w: 85., h: 26. };
    let panel = select_bounds(field, [300., 240.], [120., 185.]);
    assert!(panel.x < field.x && panel.x + panel.w <= 300.);
    assert!(panel.y > 0. && panel.y + panel.h < field.y);
    let wide = Frame { x: 10., y: 15., w: 180., h: 26. };
    let panel = select_bounds(wide, [300., 240.], [120., 185.]);
    assert!(panel.y > wide.y + wide.h && panel.w >= wide.w);
}
