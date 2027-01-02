use super::*;
use std::env;
use std::{sync::atomic::{AtomicU32, Ordering}, time::{SystemTime, UNIX_EPOCH}};

struct Config(PathBuf);

impl Config {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "easl-shortcuts-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> PathBuf {
        self.0.join("shortcuts.json")
    }

    fn open(&self) -> Shortcuts {
        let mut shortcuts = Shortcuts {
            path: Some(self.path()),
            pending: Some(Pending::Load),
            ..Shortcuts::default()
        };
        shortcuts.finish_load(load_config(&self.path()));
        shortcuts.open();
        shortcuts
    }
}

impl Drop for Config {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stroke(key: &str, modifiers: Modifiers) -> Keystroke {
    Keystroke {
        key: key.into(),
        key_char: None,
        modifiers,
    }
}

fn finish(shortcuts: &mut Shortcuts, save: Option<Save>) -> bool {
    save.is_some_and(|save| shortcuts.finish_save(save.write()))
}

fn command(shortcuts: &mut Shortcuts, command: Command) -> bool {
    let save = shortcuts.command(command);
    finish(shortcuts, save)
}

fn key(shortcuts: &mut Shortcuts, stroke: &Keystroke, held: bool) -> bool {
    let save = shortcuts.handle_key(stroke, held);
    finish(shortcuts, save)
}

fn record(shortcuts: &mut Shortcuts, action: Action, stroke: &Keystroke) -> bool {
    shortcuts.command(Command::Record(action));
    key(shortcuts, stroke, false)
}

#[test]
fn uses_the_documented_drawing_keys_and_os_primary_terminal_chord() {
    let shortcuts = Shortcuts::default();
    for (key, action) in [
        ("v", Action::Select),
        ("m", Action::Move),
        ("t", Action::Text),
        ("p", Action::Draw),
    ] {
        assert_eq!(shortcuts.lookup(&stroke(key, PLAIN)), Some(action));
    }
    assert_eq!(
        shortcuts.lookup(&stroke("t", PRIMARY)),
        Some(Action::NewTerminal)
    );
    assert_eq!(
        shortcuts.lookup(&stroke(
            "t",
            Modifiers {
                shift: true,
                ..PLAIN
            }
        )),
        None
    );
    assert_eq!(
        shortcuts.lookup(&stroke("l", PRIMARY)),
        Some(Action::Address)
    );
    assert_eq!(
        shortcuts.lookup(&stroke(",", PRIMARY)),
        Some(Action::Settings)
    );
}

#[test]
fn go_to_keeps_the_platform_chord_and_existing_navigator_binding() {
    let defaults = Shortcuts::default();
    assert_eq!(defaults.lookup(&stroke("p", PRIMARY)), Some(Action::GoTo));
    assert_eq!(
        defaults.display(Action::GoTo).as_deref(),
        Some(if MAC { "⌘P" } else { "Ctrl+P" })
    );
    let config = Config::new();
    fs::write(config.path(), serde_json::to_vec(&serde_json::json!({
        "overrides": { "showNavigator": binding("f8", PRIMARY) }
    })).unwrap()).unwrap();
    let loaded = config.open();
    assert_eq!(loaded.lookup(&stroke("p", PRIMARY)), None);
    assert_eq!(loaded.lookup(&stroke("f8", PRIMARY)), Some(Action::GoTo));
}

#[cfg(target_os = "linux")]
#[test]
fn a_terminal_leaves_the_app_the_chords_the_user_gave_it_except_ctrl_letters() {
    let ctrl_alt = Modifiers { alt: true, ..PRIMARY };
    let mut shortcuts = Shortcuts::default();
    // A chord of the user's own that types nothing in a terminal wins as it is.
    for (action, key, modifiers) in [
        (Action::GoTo, "k", PRIMARY),
        (Action::WritePrompt, "k", ctrl_alt),
        (Action::ZoomContentIn, ".", PRIMARY),
        (Action::LeaveTile, "g", PRIMARY),
        (Action::ReviewChanges, "k", PRIMARY_SHIFT),
        (Action::ClearAttention, "j", PRIMARY_SHIFT),
    ] {
        shortcuts.rebind_for_test(action, &stroke(key, modifiers));
    }
    for (key, modifiers, action) in [
        ("k", PRIMARY, None),
        // Review Changes does nothing from a terminal, so its chord there is free for Go to.
        ("k", PRIMARY_SHIFT, Some(Action::GoTo)),
        ("k", ctrl_alt, Some(Action::WritePrompt)),
        ("p", PRIMARY_SHIFT, None),
        ("i", PRIMARY_SHIFT, None),
        (".", PRIMARY, Some(Action::ZoomContentIn)),
        ("g", PRIMARY, Some(Action::LeaveTile)),
        ("escape", PRIMARY, None),
        ("j", PRIMARY, None),
        ("j", PRIMARY_SHIFT, Some(Action::ClearAttention)),
        ("[", PRIMARY, None),
        ("[", PRIMARY_SHIFT, Some(Action::NavigateBack)),
        ("}", PRIMARY, Some(Action::NavigateForward)),
        ("y", ctrl_alt, Some(Action::HideBoardChrome)),
        ("left", ctrl_alt, Some(Action::StepLeft)),
        // The shell needs these, and the app has them with Shift.
        ("t", PRIMARY, None),
        ("n", PRIMARY, None),
        ("w", PRIMARY, None),
        ("o", PRIMARY, None),
        ("t", PRIMARY_SHIFT, Some(Action::NewTerminal)),
        ("n", PRIMARY_SHIFT, Some(Action::NewNote)),
        ("w", PRIMARY_SHIFT, Some(Action::CloseTile)),
        ("o", PRIMARY_SHIFT, Some(Action::OpenBoard)),
    ] {
        assert_eq!(shortcuts.lookup_from_terminal(&stroke(key, modifiers)), action, "{key} {modifiers:?}");
    }
}

#[test]
fn the_chords_of_a_tile_are_the_mac_apps_and_a_board_never_closes_by_one() {
    let shortcuts = Shortcuts::default();
    for (key, modifiers, action) in [
        ("n", PRIMARY, Action::NewNote),
        ("o", PRIMARY, Action::OpenFileAsCode),
        ("w", PRIMARY, Action::CloseTile),
        ("t", PRIMARY, Action::NewTerminal),
        ("o", PRIMARY_SHIFT, Action::OpenBoard),
        ("o", PRIMARY_ALT, Action::OpenBoardFolder),
        ("o", THREE, Action::OpenRemote),
        ("o", PLAIN, Action::Ellipse),
        if MAC { ("t", THREE, Action::NewBoard) } else { ("n", PRIMARY_ALT, Action::NewBoard) },
        // What closes a terminal from inside it never closes the window once it is gone.
        ("w", PRIMARY_SHIFT, if MAC { Action::Close } else { Action::CloseTile }),
    ] {
        assert_eq!(shortcuts.lookup(&stroke(key, modifiers)), Some(action));
    }
    assert_eq!(shortcuts.display(Action::CloseBoard), None);
}

#[test]
fn chrome_size_defaults_and_unbound_diagonal_action_round_trip() {
    let config = Config::new();
    let mut shortcuts = config.open();
    for (key, chrome, tile) in [
        ("=", Action::IncreaseChromeTextSize, Action::ZoomContentIn),
        ("-", Action::DecreaseChromeTextSize, Action::ZoomContentOut),
        ("0", Action::ResetChromeTextSize, Action::ResetContentZoom),
    ] {
        assert_eq!(shortcuts.lookup(&stroke(key, PRIMARY_ALT)), Some(if MAC { chrome } else { tile }));
        assert_eq!(shortcuts.lookup(&stroke(key, CONTROL_COMMAND)), Some(tile));
    }
    let diagonal = Action::AllowDiagonalBoardScrolling;
    assert_eq!(shortcuts.display(diagonal), None);
    let key = stroke("f8", PRIMARY);
    assert!(record(&mut shortcuts, diagonal, &key));
    assert_eq!(config.open().lookup(&key), Some(diagonal));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_tile_zooms_from_the_terminal_with_either_chord_until_the_user_gives_one_away() {
    let config = Config::new();
    let mut shortcuts = config.open();
    let (alt, tiling) = (stroke("=", PRIMARY_ALT), stroke("=", CONTROL_COMMAND));
    for chord in [&alt, &tiling] {
        assert_eq!(shortcuts.lookup_from_terminal(chord), Some(Action::ZoomContentIn));
    }
    assert_eq!(shortcuts.display(Action::ZoomContentIn).as_deref(), Some("Ctrl+Alt+="));

    assert!(record(&mut shortcuts, Action::Duplicate, &tiling));
    assert_eq!(shortcuts.lookup(&tiling), Some(Action::Duplicate));
    assert_eq!(shortcuts.lookup(&alt), Some(Action::ZoomContentIn));

    assert!(record(&mut shortcuts, Action::ZoomContentOut, &stroke("f8", PRIMARY)));
    assert_eq!(shortcuts.lookup(&stroke("-", CONTROL_COMMAND)), None);
}

#[test]
fn lasso_can_be_bound_and_draw_does_not_take_a_saved_plain_p() {
    let config = Config::new();
    let original = serde_json::to_vec(&serde_json::json!({
        "overrides": { "moveTool": binding("p", PLAIN) }
    })).unwrap();
    fs::write(config.path(), &original).unwrap();
    let mut loaded = config.open();
    assert_eq!(loaded.lookup(&stroke("p", PLAIN)), Some(Action::Move));
    assert_eq!(loaded.display(Action::Draw), None);
    assert_eq!(loaded.display(Action::LassoSelection), None);
    assert_eq!(fs::read(config.path()).unwrap(), original);
    let key = stroke("f8", PRIMARY);
    assert!(record(&mut loaded, Action::LassoSelection, &key));
    assert_eq!(config.open().lookup(&key), Some(Action::LassoSelection));
    assert_eq!(config.open().lookup(&stroke("p", PLAIN)), Some(Action::Move));
}

#[test]
fn milestone_shortcuts_keep_open_folder_and_round_trip_a_stacking_swap() {
    let config = Config::new();
    let mut shortcuts = config.open();
    for (key, modifiers, action) in [
        ("r", PRIMARY_SHIFT, Action::ReviewChanges),
        ("r", THREE, Action::ReviewBranch),
        (if cfg!(target_os = "linux") { "y" } else { "t" }, PRIMARY_ALT, Action::HideBoardChrome),
        ("[", PRIMARY_SHIFT, Action::SendToBack),
        ("]", PRIMARY_SHIFT, Action::BringToFront),
        ("{", PRIMARY, Action::SendToBack),
        ("}", PRIMARY, Action::BringToFront),
    ] {
        assert_eq!(shortcuts.lookup(&stroke(key, modifiers)), Some(action));
    }
    assert!(!record(&mut shortcuts, Action::BringToFront, &stroke("[", PRIMARY_SHIFT)));
    assert!(matches!(shortcuts.page, Page::Conflict(Conflict { other: Action::SendToBack, .. })));
    assert!(command(&mut shortcuts, Command::Swap));
    let mut loaded = config.open();
    assert_eq!(loaded.lookup(&stroke("{", PRIMARY)), Some(Action::BringToFront));
    assert_eq!(loaded.lookup(&stroke("}", PRIMARY)), Some(Action::SendToBack));
    assert!(!command(&mut loaded, Command::Reset(Action::BringToFront)));
    assert!(command(&mut loaded, Command::Swap));
    assert_eq!(config.open().lookup(&stroke("}", PRIMARY)), Some(Action::BringToFront));
}

#[test]
fn a_milestone_default_does_not_take_an_existing_custom_chord() {
    let config = Config::new();
    let original = serde_json::to_vec(&serde_json::json!({
        "overrides": { "findInPage": binding("r", PRIMARY_SHIFT) }
    })).unwrap();
    fs::write(config.path(), &original).unwrap();
    let loaded = config.open();
    assert_eq!(loaded.lookup(&stroke("r", PRIMARY_SHIFT)), Some(Action::Find));
    assert_eq!(loaded.display(Action::ReviewChanges), None);
    assert_eq!(fs::read(config.path()).unwrap(), original);
}

#[test]
fn duplicate_uses_primary_d_unless_a_custom_chord_owns_it() {
    let config = Config::new();
    let chord = stroke("d", PRIMARY);
    assert_eq!(config.open().lookup(&chord), Some(Action::Duplicate));
    fs::write(config.path(), serde_json::to_vec(&serde_json::json!({
        "overrides": { "findInPage": binding("d", PRIMARY) }
    })).unwrap()).unwrap();
    assert_eq!(config.open().lookup(&chord), Some(Action::Find));
}

#[test]
fn hide_board_chrome_default_round_trips_under_the_swift_id() {
    let action = Action::HideBoardChrome;
    let default = action.default_binding().unwrap();
    assert!(action.validate(Some(default)).is_ok());
    if cfg!(target_os = "linux") {
        assert_ne!(default, binding("t", PRIMARY_ALT));
    }
    let config = Config::new();
    let mut shortcuts = config.open();
    assert!(record(&mut shortcuts, action, &stroke("u", PRIMARY_ALT)));
    assert_eq!(config.open().lookup(&stroke("u", PRIMARY_ALT)), Some(action));
    assert!(fs::read_to_string(config.path()).unwrap().contains("\"toggleCanvasChrome\""));
}

#[test]
fn lifecycle_defaults_do_not_invalidate_existing_custom_chords() {
    let config = Config::new();
    let original = serde_json::to_vec(&serde_json::json!({
        "overrides": {
            "newTerminal": binding("o", PRIMARY),
            "findInPage": binding("w", PRIMARY)
        }
    }))
    .unwrap();
    fs::write(config.path(), &original).unwrap();
    let shortcuts = config.open();
    assert_eq!(shortcuts.lookup(&stroke("o", PRIMARY)), Some(Action::NewTerminal));
    assert_eq!(shortcuts.lookup(&stroke("w", PRIMARY)), Some(Action::Find));
    assert_eq!(shortcuts.display(Action::OpenFileAsCode), None);
    // Closing a tile keeps the chord that it has in a terminal.
    assert_eq!(shortcuts.display(Action::CloseTile).as_deref(), (!MAC).then_some("Ctrl+Shift+W"));
    assert_eq!(fs::read(config.path()).unwrap(), original);
}

#[test]
fn chrome_defaults_keep_all_saved_chords_including_their_conflicts() {
    let config = Config::new();
    let original = serde_json::to_vec(&serde_json::json!({
        "overrides": {
            "zoomIn": binding("=", PRIMARY_ALT),
            "zoomOut": binding("-", PRIMARY_ALT),
            "zoomToFit": binding("0", PRIMARY_ALT),
            "newNote": binding("f9", PRIMARY),
        }
    })).unwrap();
    fs::write(config.path(), &original).unwrap();
    let loaded = config.open();
    for (key, saved, new) in [
        ("=", Action::ZoomIn, if MAC { Action::IncreaseChromeTextSize } else { Action::ZoomContentIn }),
        ("-", Action::ZoomOut, if MAC { Action::DecreaseChromeTextSize } else { Action::ZoomContentOut }),
        ("0", Action::ZoomFit, if MAC { Action::ResetChromeTextSize } else { Action::ResetContentZoom }),
    ] {
        assert_eq!(loaded.lookup(&stroke(key, PRIMARY_ALT)), Some(saved));
        // A tile's zoom keeps its other chord.
        assert!(MAC || loaded.lookup(&stroke(key, CONTROL_COMMAND)) == Some(new));
        assert_eq!(loaded.display(new).is_some(), !MAC);
    }
    assert_eq!(loaded.lookup(&stroke("f9", PRIMARY)), Some(Action::NewNote));
    assert_eq!(fs::read(config.path()).unwrap(), original);
}

#[cfg(not(target_os = "macos"))]
#[test]
fn existing_alt_arrow_binding_stays_with_its_command() {
    let config = Config::new();
    let original = serde_json::to_vec(&serde_json::json!({
        "overrides": { "moveTool": binding("right", PRIMARY_ALT) }
    }))
    .unwrap();
    fs::write(config.path(), &original).unwrap();
    let shortcuts = config.open();
    assert_eq!(shortcuts.lookup(&stroke("right", PRIMARY_ALT)), Some(Action::Move));
    assert_eq!(shortcuts.display(Action::StepRight).as_deref(), Some("Ctrl+Alt+L"));
    assert_eq!(shortcuts.lookup(&stroke("left", PRIMARY_ALT)), Some(Action::StepLeft));
    assert_eq!(fs::read(config.path()).unwrap(), original);
}

#[test]
fn the_keys_of_vim_step_beside_the_arrows_unless_the_user_gave_them_away() {
    let config = Config::new();
    let shortcuts = config.open();
    for (key, action, shown) in [
        ("h", Action::StepLeft, if MAC { "⌥⌘← or H" } else { "Ctrl+Alt+← or H" }),
        ("j", Action::StepDown, if MAC { "⌥⌘↓ or J" } else { "Ctrl+Alt+↓ or J" }),
        ("k", Action::StepUp, if MAC { "⌥⌘↑ or K" } else { "Ctrl+Alt+↑ or K" }),
        ("l", Action::StepRight, if MAC { "⌥⌘→ or L" } else { "Ctrl+Alt+→ or L" }),
    ] {
        assert_eq!(shortcuts.lookup(&stroke(key, PRIMARY_ALT)), Some(action));
        assert_eq!(shortcuts.lookup_from_terminal(&stroke(key, PRIMARY_ALT)), Some(action));
        assert_eq!(shortcuts.display(action).as_deref(), Some(shown));
    }

    fs::write(config.path(), serde_json::to_vec(&serde_json::json!({
        "overrides": { "moveTool": binding("l", PRIMARY_ALT), "stepDown": binding("f9", PRIMARY) }
    })).unwrap()).unwrap();
    let shortcuts = config.open();
    assert_eq!(shortcuts.lookup(&stroke("l", PRIMARY_ALT)), Some(Action::Move));
    assert_eq!(shortcuts.display(Action::StepRight).as_deref(), Some(if MAC { "⌥⌘→" } else { "Ctrl+Alt+→" }));
    assert_eq!(shortcuts.lookup(&stroke("j", PRIMARY_ALT)), None);
}

#[test]
fn hyper_arrows_go_through_tiles_and_zoom_levels_also_from_a_terminal() {
    let config = Config::new();
    let mut shortcuts = config.open();
    for (key, action) in [
        ("left", Action::PreviousTile),
        ("right", Action::NextTile),
        ("up", Action::ZoomInToPreset),
        ("down", Action::ZoomOutToPreset),
    ] {
        // macOS reports an arrow with Function.
        let hyper = stroke(key, Modifiers { function: MAC, ..HYPER });
        assert_eq!(shortcuts.lookup(&hyper), Some(action));
        assert_eq!(shortcuts.lookup_from_terminal(&hyper), Some(action));
    }
    assert!(command(&mut shortcuts, Command::Clear(Action::NextTile)));
    assert_eq!(config.open().lookup(&stroke("right", HYPER)), None);
}

#[test]
fn macos_arrow_events_ignore_function_without_loosening_other_chords() {
    let shortcuts = Shortcuts::default();
    let mac_chord = Modifiers { platform: true, alt: true, ..PLAIN };
    let mac_event = Modifiers { function: true, ..mac_chord };
    let native_event = Modifiers { function: true, ..PRIMARY_ALT };
    for (key, action) in [
        ("left", Action::StepLeft),
        ("right", Action::StepRight),
        ("up", Action::StepUp),
        ("down", Action::StepDown),
    ] {
        assert_eq!(event_modifiers(key, mac_event, true), mac_chord);
        assert_eq!(event_modifiers(key, native_event, false), native_event);
        assert_eq!(shortcuts.lookup(&stroke(key, PRIMARY_ALT)), Some(action));
        assert_eq!(shortcuts.lookup(&stroke(key, native_event)), MAC.then_some(action));
    }
    assert_eq!(event_modifiers("b", mac_event, true), mac_event);
}

#[test]
fn saves_layout_symbols_named_keys_and_explicit_clears_then_restores_defaults() {
    let config = Config::new();
    let mut shortcuts = config.open();
    let symbol = Keystroke {
        key_char: Some("+".into()),
        ..stroke("§", PRIMARY)
    };
    assert!(record(&mut shortcuts, Action::ZoomOut, &symbol));
    assert!(record(
        &mut shortcuts,
        Action::ReloadPage,
        &stroke("Page_Down", PRIMARY)
    ));
    assert!(command(&mut shortcuts, Command::Clear(Action::ZoomIn)));

    let mut loaded = config.open();
    assert_eq!(loaded.lookup(&symbol), Some(Action::ZoomOut));
    assert_eq!(loaded.lookup(&stroke("+", PRIMARY)), None);
    assert_eq!(loaded.lookup(&stroke("-", PRIMARY)), None);
    assert_eq!(
        loaded.lookup(&stroke("pagedown", PRIMARY)),
        Some(Action::ReloadPage)
    );
    assert_eq!(
        loaded.display(Action::ReloadPage).as_deref(),
        Some(if MAC {
            "⌘Page Down"
        } else {
            "Ctrl+Page Down"
        })
    );
    assert_eq!(loaded.display(Action::ZoomIn), None);

    assert!(command(&mut loaded, Command::Reset(Action::ZoomOut)));
    assert!(!config.open().is_default(Action::ReloadPage));
    assert!(command(&mut loaded, Command::RestoreDefaults));
    let loaded = config.open();
    assert_eq!(loaded.lookup(&stroke("-", PRIMARY)), Some(Action::ZoomOut));
    assert_eq!(loaded.lookup(&stroke("=", PRIMARY)), Some(Action::ZoomIn));
    assert_eq!(
        loaded.lookup(&stroke("R", PRIMARY)),
        Some(Action::ReloadPage)
    );
}

#[test]
fn rejects_reserved_chords_and_plain_global_keys_without_ending_recording() {
    let config = Config::new();
    let mut shortcuts = config.open();
    shortcuts.command(Command::Record(Action::NewTerminal));
    let platform = Modifiers {
        platform: true,
        ..PLAIN
    };
    let control = Modifiers {
        control: true,
        ..PLAIN
    };
    let system = if MAC {
        stroke("tab", platform)
    } else {
        stroke("f4", Modifiers { alt: true, ..PLAIN })
    };
    for chord in [
        stroke("l", platform),
        stroke("L", control),
        system,
        stroke("z", PLAIN),
        stroke(
            "Z",
            Modifiers {
                shift: true,
                ..PLAIN
            },
        ),
    ] {
        assert!(!key(&mut shortcuts, &chord, false));
        assert!(shortcuts.error.is_some(), "{chord:?}");
        assert!(matches!(shortcuts.page, Page::Record(Action::NewTerminal)));
        assert!(!config.path().exists());
    }
    assert!(!key(&mut shortcuts, &stroke("1", PRIMARY), true));
    assert!(!key(&mut shortcuts, &stroke("escape", PLAIN), false));
    assert_eq!(
        shortcuts.lookup(&stroke("l", PRIMARY)),
        Some(Action::Address)
    );
    assert_eq!(
        shortcuts.lookup(&stroke("t", PRIMARY)),
        Some(Action::NewTerminal)
    );
    assert!(!config.path().exists());
}

#[test]
fn navigate_back_cannot_be_recorded_or_loaded_as_another_action() {
    let config = Config::new();
    let mut shortcuts = config.open();
    let back = stroke("[", PRIMARY);
    assert!(!record(&mut shortcuts, Action::Find, &back));
    assert!(matches!(shortcuts.page, Page::Record(Action::Find)));
    assert!(shortcuts.error.as_deref().unwrap().contains("Navigate Back"));
    assert!(!config.path().exists());

    let bytes = serde_json::to_vec(&serde_json::json!({
        "overrides": { "findInPage": binding("[", PRIMARY) }
    })).unwrap();
    fs::write(config.path(), &bytes).unwrap();
    let loaded = config.open();
    assert!(loaded.load_error.as_deref().unwrap().contains("Navigate Back"));
    assert_eq!(loaded.lookup(&back), Some(Action::NavigateBack));
    assert_eq!(fs::read(config.path()).unwrap(), bytes);
}

#[test]
fn needs_you_and_clear_attention_keep_their_recorded_bindings() {
    let config = Config::new();
    let mut shortcuts = config.open();
    let default = stroke("j", PRIMARY);
    assert_eq!(shortcuts.lookup(&default), Some(Action::GoToNextNeedsYou));
    assert!(shortcuts.display(Action::ClearAttention).is_none());
    let next = stroke("k", PRIMARY);
    let clear = stroke("u", PRIMARY);
    assert!(record(&mut shortcuts, Action::GoToNextNeedsYou, &next));
    assert!(record(&mut shortcuts, Action::ClearAttention, &clear));
    let loaded = config.open();
    assert_eq!(loaded.lookup(&default), None);
    assert_eq!(loaded.lookup(&next), Some(Action::GoToNextNeedsYou));
    assert_eq!(loaded.lookup(&clear), Some(Action::ClearAttention));
}

#[cfg(target_os = "linux")]
#[test]
fn rebinding_write_prompt_persists_and_leaves_typing_tile_keys_alone() {
    use super::super::tests::{press_viewer_key, with_keyboard_board};

    let config = Config::new();
    let mut shortcuts = config.open();
    assert!(!record(&mut shortcuts, Action::WritePrompt, &stroke("n", PRIMARY)));
    assert!(matches!(shortcuts.page,
        Page::Conflict(Conflict { action: Action::WritePrompt, other: Action::NewNote, .. })));
    assert!(!config.path().exists());
    assert!(record(&mut shortcuts, Action::WritePrompt, &stroke("u", PRIMARY)));
    let mut loaded = config.open();
    assert_eq!(loaded.lookup(&stroke("i", PRIMARY)), None);
    loaded.command(Command::Done);
    with_keyboard_board(serde_json::json!([{
        "type": "terminal", "id": "obj_term", "rev": 1, "z": 0,
        "frame": {"x": 40, "y": 40, "w": 300, "h": 190}, "props": {},
    }]), move |cx, handle| {
        handle.update(cx, |viewer, window, cx| {
            viewer.shortcuts = loaded;
            press_viewer_key(viewer, window, cx, "ctrl-i");
            assert!(!viewer.composer.focused());

            viewer.selection.select("obj_term");
            viewer.terminals.focus("obj_term".into());
            press_viewer_key(viewer, window, cx, "ctrl-u");
            assert_eq!(viewer.terminals.typing(), Some("obj_term"));
            assert!(!viewer.composer.focused());

            viewer.terminals.blur();
            press_viewer_key(viewer, window, cx, "ctrl-u");
            assert!(viewer.composer_owns_input());
        }).unwrap();
    });
}

#[cfg(target_os = "linux")]
#[test]
fn an_existing_drawing_shortcut_wins_over_navigate_forward() {
    use super::super::{
        Tool,
        app_menu::Invoke,
        tests::{press_viewer_key, with_keyboard_board},
    };
    use serde_json::json;

    let config = Config::new();
    let existing = serde_json::to_vec(&json!({
        "overrides": { "moveTool": binding("]", PRIMARY) }
    }))
    .unwrap();
    fs::write(config.path(), &existing).unwrap();
    let mut loaded = config.open();
    assert_eq!(loaded.lookup(&stroke("]", PRIMARY)), Some(Action::Move));
    loaded.command(Command::Done);
    with_keyboard_board(
        json!([{
            "id": "obj_note", "type": "note", "rev": 1, "z": 0,
            "frame": {"x": 4000, "y": 0, "w": 350, "h": 250}, "props": {}
        }]),
        move |cx, handle| {
            handle
                .update(cx, |viewer, window, cx| {
                    viewer.shortcuts = loaded;
                    let frame = viewer
                        .scene
                        .as_ref()
                        .unwrap()
                        .object("obj_note")
                        .unwrap()
                        .frame;
                    viewer.show_link_target("obj_note", frame, window);
                    press_viewer_key(viewer, window, cx, "ctrl-[");
                    press_viewer_key(viewer, window, cx, "ctrl-]");
                    assert!(viewer.tool == Tool::Move);
                    assert_eq!(viewer.selection.single(), None);

                    viewer.menu_invoke(&Invoke(Action::NavigateForward), window, cx);
                    assert_eq!(viewer.selection.single(), Some("obj_note"));
                })
                .unwrap();
        },
    );
}

#[test]
fn fixed_canvas_keys_cannot_be_recorded_or_loaded_for_move() {
    let shift = Modifiers { shift: true, ..PLAIN };
    for chord in [
        stroke("/", PLAIN),
        stroke("i", PLAIN),
        stroke("enter", PLAIN),
        stroke("tab", PLAIN),
        stroke("tab", shift),
        stroke("escape", PLAIN),
        stroke("[", PRIMARY),
        stroke("r", PLAIN),
    ] {
        let config = Config::new();
        let mut shortcuts = config.open();
        assert!(!record(&mut shortcuts, Action::Move, &chord), "{chord:?}");
        if chord.key != "escape" {
            assert!(shortcuts.error.is_some(), "{chord:?}");
        }
        assert!(!config.path().exists(), "{chord:?}");

        let bytes = serde_json::to_vec(&serde_json::json!({
            "overrides": { "moveTool": binding(&chord.key, chord.modifiers) }
        })).unwrap();
        fs::write(config.path(), &bytes).unwrap();
        assert!(config.open().load_error.is_some(), "{chord:?}");
        assert_eq!(fs::read(config.path()).unwrap(), bytes);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_saved_move_override_runs_on_canvas_and_find_and_inspect_still_open() {
    use crate::{Launch, Source, viewer::{Availability, Tool, open}};
    use easl_desktop::Scene;
    use gpui::{KeyDownEvent, Window};

    let config = Config::new();
    assert!(record(&mut config.open(), Action::Move, &stroke("u", PLAIN)));
    gpui_platform::headless().run(move |cx| {
        let window = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
            open(Launch {
                source: Source::Reply(Default::default()),
                board: Some("brd_shortcuts".into()),
                no_recent: true,
            }, window, cx)
        }).unwrap();
        window.update(cx, |viewer, window, cx| {
            let snapshot = r#"{
                "board": "brd_shortcuts", "root": "/shortcuts", "revision": 1,
                "objects": [{"id":"obj_note", "type":"note", "rev":1, "z":0,
                    "frame":{"x":0, "y":0, "w":200, "h":120}, "props":{}}]
            }"#;
            let mut scene = Scene::from_snapshot(serde_json::from_str(snapshot).unwrap());
            scene.opening = Some("o1".into());
            viewer.scene = Some(scene);
            viewer.availability = Availability::Live;
            viewer.shortcuts = config.open();
            viewer.shortcuts.command(Command::Done);
            assert!(viewer.keyboard.is_focused(window));
            assert!(viewer.tool == Tool::Select);

            let press = |viewer: &mut Viewer, key, window: &mut Window, cx: &mut Context<Viewer>| {
                let event = KeyDownEvent {
                    native_key_code: None,
                    keystroke: stroke(key, PLAIN),
                    is_held: false,
                    prefer_character_input: false,
                };
                viewer.key_down(&event, window, cx);
                viewer.answering.key_up(&event.keystroke);
            };
            press(viewer, "u", window, cx);
            assert!(viewer.tool == Tool::Move);
            press(viewer, "/", window, cx);
            assert!(viewer.find.is_some());
            press(viewer, "escape", window, cx);
            assert!(viewer.find.is_none());
            viewer.selection.select("obj_note");
            press(viewer, "i", window, cx);
            assert!(viewer.inspector.is_some());
        }).unwrap();
        cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
    });
}

#[test]
fn conflict_and_reset_are_transactional_until_swap_is_confirmed() {
    let config = Config::new();
    let mut shortcuts = config.open();
    let note = stroke("n", PRIMARY);
    let terminal = stroke("t", PRIMARY);

    assert!(!record(&mut shortcuts, Action::NewTerminal, &note));
    assert!(matches!(
        &shortcuts.page,
        Page::Conflict(Conflict {
            other: Action::NewNote,
            ..
        })
    ));
    assert_eq!(shortcuts.lookup(&note), Some(Action::NewNote));
    shortcuts.command(Command::Cancel);
    assert!(!config.path().exists());
    assert_eq!(shortcuts.lookup(&terminal), Some(Action::NewTerminal));

    record(&mut shortcuts, Action::NewTerminal, &note);
    assert!(command(&mut shortcuts, Command::Swap));
    let mut loaded = config.open();
    assert_eq!(loaded.lookup(&note), Some(Action::NewTerminal));
    assert_eq!(loaded.lookup(&terminal), Some(Action::NewNote));
    let before = fs::read(config.path()).unwrap();

    assert!(!command(&mut loaded, Command::Reset(Action::NewTerminal)));
    assert!(matches!(
        &loaded.page,
        Page::Conflict(Conflict {
            other: Action::NewNote,
            ..
        })
    ));
    assert!(!key(&mut loaded, &stroke("escape", PLAIN), false));
    assert_eq!(fs::read(config.path()).unwrap(), before);
    assert_eq!(loaded.lookup(&terminal), Some(Action::NewNote));

    loaded.command(Command::Reset(Action::NewTerminal));
    assert!(key(&mut loaded, &stroke("enter", PLAIN), false));
    let loaded = config.open();
    assert_eq!(loaded.lookup(&note), Some(Action::NewNote));
    assert_eq!(loaded.lookup(&terminal), Some(Action::NewTerminal));
    assert!(loaded.is_default(Action::NewTerminal));
}

#[test]
fn drawing_to_global_conflict_rejects_plain_swap_but_unbound_swap_clears_the_other_action() {
    let config = Config::new();
    let mut shortcuts = config.open();
    let terminal = stroke("t", PRIMARY);
    assert!(!record(&mut shortcuts, Action::Move, &terminal));
    assert!(
        shortcuts
            .error
            .as_ref()
            .is_some_and(|error| error.contains(Action::NewTerminal.label()))
    );
    assert!(matches!(shortcuts.page, Page::Record(Action::Move)));
    assert_eq!(shortcuts.lookup(&stroke("m", PLAIN)), Some(Action::Move));
    assert_eq!(shortcuts.lookup(&terminal), Some(Action::NewTerminal));
    assert!(!config.path().exists());

    assert!(command(&mut shortcuts, Command::Clear(Action::Move)));
    assert!(!record(&mut shortcuts, Action::Move, &terminal));
    assert!(command(&mut shortcuts, Command::Swap));
    let loaded = config.open();
    assert_eq!(loaded.lookup(&terminal), Some(Action::Move));
    assert_eq!(loaded.display(Action::NewTerminal), None);
}

#[test]
fn failed_atomic_replace_keeps_live_bindings_and_removes_its_temp_file() {
    let config = Config::new();
    let mut shortcuts = config.open();
    assert!(command(&mut shortcuts, Command::Clear(Action::NewTerminal)));
    let save = shortcuts.command(Command::Clear(Action::NewNote)).unwrap();
    let result = write_bindings(
        &save.path,
        &save.overrides,
        &save.mode,
        |step| {
            if matches!(step, WriteStep::Replace) {
                fs::remove_file(&save.path).unwrap();
                fs::create_dir(&save.path).unwrap();
            }
        },
    );
    assert!(result.is_err());
    assert!(!shortcuts.finish_save(result.map(|()| save.overrides)));
    assert!(
        shortcuts
            .error
            .as_ref()
            .is_some_and(|error| error.starts_with("Could not save"))
    );
    assert_eq!(shortcuts.lookup(&stroke("t", PRIMARY)), None);
    assert_eq!(shortcuts.lookup(&stroke("n", PRIMARY)), Some(Action::NewNote));
    assert!(fs::read_dir(&config.0).unwrap().all(|entry| !entry.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
}

#[test]
fn edits_wait_for_load_and_only_one_disk_replace_can_be_pending() {
    let config = Config::new();
    let t = stroke("t", PRIMARY);
    let n = stroke("n", PRIMARY);
    let mut shortcuts = Shortcuts {
        pending: Some(Pending::Load),
        path: Some(config.path()),
        ..Shortcuts::default()
    };
    shortcuts.open();
    assert!(shortcuts.command(Command::RestoreDefaults).is_none());
    shortcuts.finish_load(load_config(&config.path()));

    let save = shortcuts.command(Command::Clear(Action::NewTerminal)).unwrap();
    assert!(!config.path().exists());
    assert_eq!(shortcuts.lookup(&t), Some(Action::NewTerminal));
    assert!(shortcuts.command(Command::Clear(Action::NewNote)).is_none());
    shortcuts.handle_key(&stroke("escape", PLAIN), false);
    assert!(!shortcuts.is_open());
    let result = save.write();
    assert_eq!(config.open().lookup(&t), None);
    assert_eq!(shortcuts.lookup(&t), Some(Action::NewTerminal));
    assert!(shortcuts.finish_save(result));
    assert!(!shortcuts.is_open());
    assert_eq!(shortcuts.lookup(&t), None);
    assert_eq!(shortcuts.lookup(&n), Some(Action::NewNote));

    shortcuts.open();
    assert!(command(&mut shortcuts, Command::Clear(Action::NewNote)));
    let loaded = config.open();
    assert_eq!(loaded.lookup(&t), None);
    assert_eq!(loaded.lookup(&n), None);
}

#[test]
fn a_second_viewer_cannot_restore_a_binding_cleared_after_it_loaded() {
    let config = Config::new();
    let mut first = config.open();
    let mut second = config.open();
    let t = stroke("t", PRIMARY);
    let n = stroke("n", PRIMARY);
    let stale = second.command(Command::Clear(Action::NewNote)).unwrap();

    assert!(command(&mut first, Command::Clear(Action::NewTerminal)));
    assert!(!second.finish_save(stale.write()));
    assert!(second.error.as_deref().unwrap().contains("Another viewer"));
    assert_eq!(second.lookup(&n), Some(Action::NewNote));
    let mut reopened = config.open();
    assert_eq!(reopened.lookup(&t), None);
    assert_eq!(reopened.lookup(&n), Some(Action::NewNote));

    assert!(command(&mut reopened, Command::Clear(Action::NewNote)));
    let loaded = config.open();
    assert_eq!(loaded.lookup(&t), None);
    assert_eq!(loaded.lookup(&n), None);
}

#[test]
fn restore_defaults_rejects_a_stale_valid_baseline() {
    let config = Config::new();
    let mut first = config.open();
    assert!(command(&mut first, Command::Clear(Action::NewTerminal)));
    let mut second = config.open();
    assert!(command(&mut first, Command::Clear(Action::NewNote)));
    let current = fs::read(config.path()).unwrap();

    assert!(!command(&mut second, Command::RestoreDefaults));
    assert!(second.error.as_deref().unwrap().contains("Another viewer"));
    assert_eq!(fs::read(config.path()).unwrap(), current);
}

#[cfg(unix)]
#[test]
fn restore_defaults_rejects_a_defaults_file_created_after_loading() {
    use std::os::unix::fs::MetadataExt;

    let config = Config::new();
    let path = config.path();
    let mut first = config.open();
    let mut second = config.open();
    assert!(!path.exists());

    let restore = second.command(Command::RestoreDefaults).unwrap();
    assert!(!second.finish_save(Ok(restore.write().unwrap())));
    let inode = fs::metadata(&path).unwrap().ino();
    assert!(!command(&mut first, Command::RestoreDefaults));
    assert!(first.error.as_deref().unwrap().contains("Another viewer"));
    assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
}

#[cfg(unix)]
#[test]
fn restore_defaults_keeps_an_equivalent_config_file() {
    use std::os::unix::fs::MetadataExt;

    let config = Config::new();
    let path = config.path();
    let bytes = serde_json::to_vec(&serde_json::json!({
        "overrides": { "moveTool": binding("m", PLAIN) }
    })).unwrap();
    fs::write(&path, &bytes).unwrap();
    let inode = fs::metadata(&path).unwrap().ino();

    let mut shortcuts = config.open();
    assert!(shortcuts.load_error.is_none());
    let restore = shortcuts.command(Command::RestoreDefaults).unwrap();
    assert!(!shortcuts.finish_save(Ok(restore.write().unwrap())));
    assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn concurrent_saves_hold_the_sibling_lock_from_validation_through_rename() {
    use std::{sync::mpsc::channel, thread, time::Duration};

    let config = Config::new();
    let mut first = config.open();
    let mut second = config.open();
    let first_save = first.command(Command::Clear(Action::NewTerminal)).unwrap();
    let second_save = second.command(Command::Clear(Action::NewNote)).unwrap();
    let lock_path = config.path().with_extension("lock");
    let assert_locked = || {
        let rival = fs::OpenOptions::new().write(true).open(&lock_path).unwrap();
        assert!(matches!(rival.try_lock(), Err(fs::TryLockError::WouldBlock)));
    };
    let timeout = Duration::from_secs(5);

    let (first_result, second_result) = thread::scope(|scope| {
        let (replacing, wait_for_replace) = channel();
        let (contending, wait_for_contender) = channel();
        let second = scope.spawn(move || {
            wait_for_replace.recv_timeout(timeout).unwrap();
            write_bindings(
                &second_save.path,
                &second_save.overrides,
                &second_save.mode,
                |step| {
                    if matches!(step, WriteStep::Lock) {
                        assert_locked();
                        contending.send(()).unwrap();
                    }
                },
            )
        });
        let first = write_bindings(
            &first_save.path,
            &first_save.overrides,
            &first_save.mode,
            move |step| match step {
                WriteStep::Lock => {}
                WriteStep::Read => assert_locked(),
                WriteStep::Replace => {
                    replacing.send(()).unwrap();
                    wait_for_contender.recv_timeout(timeout).unwrap();
                }
            },
        );
        (first, second.join().unwrap())
    });

    first_result.unwrap();
    assert!(second_result.unwrap_err().to_string().contains("Another viewer"));
    let loaded = config.open();
    assert_eq!(loaded.lookup(&stroke("t", PRIMARY)), None);
    assert_eq!(loaded.lookup(&stroke("n", PRIMARY)), Some(Action::NewNote));
}

#[cfg(unix)]
#[test]
fn a_dangling_config_symlink_survives_until_restore_defaults() {
    let config = Config::new();
    let path = config.path();
    let target = config.0.join("unavailable.json");
    let mut already_open = config.open();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    let mut shortcuts = config.open();

    assert!(shortcuts.load_error.is_some());
    assert!(shortcuts.command(Command::Clear(Action::NewNote)).is_none());
    assert!(!command(&mut already_open, Command::Clear(Action::NewNote)));
    assert_eq!(fs::read_link(&path).unwrap(), target);

    let restore = shortcuts.command(Command::RestoreDefaults).unwrap();
    shortcuts.finish_save(restore.write());
    assert!(shortcuts.load_error.is_none());
    assert!(fs::symlink_metadata(&path).unwrap().is_file());
    assert_eq!(read_config(&path).unwrap(), Some(Overrides::new()));
    assert!(!target.exists());
    assert!(fs::read_dir(settings::recovery_dir(&path)).unwrap().flatten()
        .any(|entry| fs::read_link(entry.path().join("shortcuts.json")).is_ok_and(|link| link == target)));
}

#[cfg(unix)]
#[test]
fn recovery_restore_cannot_overwrite_a_config_repaired_by_another_viewer() {
    let config = Config::new();
    let path = config.path();
    std::os::unix::fs::symlink(config.0.join("unavailable.json"), &path).unwrap();
    let mut first = config.open();
    let mut second = config.open();
    assert!(first.load_error.is_some());

    assert!(!command(&mut second, Command::RestoreDefaults));
    assert!(second.load_error.is_none());
    assert!(!command(&mut first, Command::RestoreDefaults));
    assert!(first.error.as_deref().unwrap().contains("Another viewer"));

    let custom = stroke("1", PRIMARY);
    assert!(record(&mut second, Action::NewNote, &custom));
    let current = fs::read(&path).unwrap();
    assert!(!command(&mut first, Command::RestoreDefaults));
    assert!(first.error.as_deref().unwrap().contains("Another viewer"));
    assert_eq!(fs::read(&path).unwrap(), current);
    assert_eq!(config.open().lookup(&custom), Some(Action::NewNote));
}

#[test]
fn valid_shortcuts_load_and_keep_saving_without_writable_recovery() {
    let config = Config::new();
    let path = config.path();
    let lock = path.with_extension("lock");
    fs::write(&path, r#"{"overrides":{"newTerminal":null}}"#).unwrap();
    fs::write(settings::recovery_dir(&path), b"unavailable").unwrap();
    fs::create_dir(&lock).unwrap();

    let mut shortcuts = config.open();
    assert!(shortcuts.load_error.is_none());
    assert_eq!(shortcuts.lookup(&stroke("t", PRIMARY)), None);

    fs::remove_dir(lock).unwrap();
    assert!(command(&mut shortcuts, Command::Clear(Action::NewNote)));
    assert!(command(&mut shortcuts, Command::Reset(Action::NewTerminal)));
    let reopened = config.open();
    assert_eq!(reopened.lookup(&stroke("t", PRIMARY)), Some(Action::NewTerminal));
    assert_eq!(reopened.lookup(&stroke("n", PRIMARY)), None);
}

#[test]
fn invalid_shortcuts_keep_the_last_good_across_reopen_and_reset_even_in_the_original_viewer() {
    let config = Config::new();
    let t = stroke("t", PRIMARY);
    let mut open = config.open();
    assert!(command(&mut open, Command::Clear(Action::NewTerminal)));
    fs::write(config.path(), "{invalid").unwrap();
    let reopened = config.open();
    assert_eq!(reopened.lookup(&t), None);
    assert!(reopened.load_error.as_deref().unwrap().contains("last good shortcuts"));
    assert!(command(&mut open, Command::RestoreDefaults));
    assert_eq!(open.lookup(&t), Some(Action::NewTerminal));
    assert_eq!(config.open().lookup(&t), Some(Action::NewTerminal));
}

#[test]
fn desktop_reset_preserves_a_shortcut_draft_saved_since_opening_settings() {
    let config = Config::new();
    let mut viewer = config.open();
    let mut editor = config.open();
    assert!(command(&mut editor, Command::Clear(Action::NewTerminal)));
    let draft = fs::read(config.path()).unwrap();

    let reset = viewer.begin_desktop_reset();
    finish(&mut viewer, reset);
    assert_eq!(config.open().lookup(&stroke("t", PRIMARY)), Some(Action::NewTerminal));
    assert!(fs::read_dir(settings::recovery_dir(&config.path())).unwrap().flatten()
        .any(|entry| fs::read(entry.path().join("shortcuts.json")).is_ok_and(|saved| saved == draft)));
}

#[test]
fn invalid_files_are_preserved_until_explicit_restore() {
    let duplicate = serde_json::to_vec(&serde_json::json!({
        "overrides": { "newNote": null, "newTerminal": binding("p", PRIMARY) }
    })).unwrap();
    for bytes in [b"{malformed".as_slice(), duplicate.as_slice()] {
        let config = Config::new();
        fs::write(config.path(), bytes).unwrap();
        let mut shortcuts = config.open();
        assert!(shortcuts.load_error.is_some());
        assert_eq!(shortcuts.lookup(&stroke("n", PRIMARY)), Some(Action::NewNote));

        assert!(!record(&mut shortcuts, Action::NewTerminal, &stroke("1", PRIMARY)));
        assert!(!command(&mut shortcuts, Command::Clear(Action::NewNote)));
        assert!(!command(&mut shortcuts, Command::Reset(Action::NewNote)));
        assert!(!command(&mut shortcuts, Command::Swap));
        assert_eq!(fs::read(config.path()).unwrap(), bytes);
        assert!(shortcuts.load_error.is_some());

        let restore = shortcuts.command(Command::RestoreDefaults).unwrap();
        assert_eq!(fs::read(config.path()).unwrap(), bytes);
        assert!(shortcuts.load_error.is_some());
        shortcuts.finish_save(restore.write());
        assert!(shortcuts.load_error.is_none());
        assert_eq!(read_config(&config.path()).unwrap(), Some(Overrides::new()));
        assert!(fs::read_dir(settings::recovery_dir(&config.path())).unwrap().flatten()
            .any(|entry| fs::read(entry.path().join("shortcuts.json")).as_deref().is_ok_and(|draft| draft == bytes)));
        assert!(command(&mut shortcuts, Command::Clear(Action::NewNote)));
        assert_eq!(config.open().lookup(&stroke("n", PRIMARY)), None);
    }
}
