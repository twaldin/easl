use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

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
        shortcuts.finish_load(read_bindings(&self.path()));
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
    fs::remove_file(config.path()).unwrap();
    fs::create_dir(config.path()).unwrap();
    assert!(!command(&mut shortcuts, Command::RestoreDefaults));
    assert!(
        shortcuts
            .error
            .as_ref()
            .is_some_and(|error| error.starts_with("Could not save"))
    );
    assert_eq!(shortcuts.lookup(&stroke("t", PRIMARY)), None);
    let files: std::collections::BTreeSet<_> = fs::read_dir(&config.0)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(
        files,
        [config.path(), config.path().with_extension("lock")].into()
    );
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
    shortcuts.finish_load(read_bindings(&config.path()));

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
    assert!(read_bindings(&path).unwrap().is_empty());
    assert!(!target.exists());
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
        assert!(read_bindings(&config.path()).unwrap().is_empty());
        assert!(command(&mut shortcuts, Command::Clear(Action::NewNote)));
        assert_eq!(config.open().lookup(&stroke("n", PRIMARY)), None);
    }
}
