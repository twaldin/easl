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
        let mut shortcuts = Shortcuts::with_path(Some(self.path()));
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

fn record(shortcuts: &mut Shortcuts, action: Action, key: &Keystroke) -> bool {
    shortcuts.command(Command::Record(action));
    shortcuts.handle_key(key, false)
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
    assert!(shortcuts.command(Command::Clear(Action::ZoomIn)));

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

    assert!(loaded.command(Command::Reset(Action::ZoomOut)));
    assert!(!config.open().is_default(Action::ReloadPage));
    assert!(loaded.command(Command::RestoreDefaults));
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
    for key in [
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
        assert!(!shortcuts.handle_key(&key, false));
        assert!(shortcuts.error.is_some(), "{key:?}");
        assert!(matches!(shortcuts.page, Page::Record(Action::NewTerminal)));
        assert!(!config.path().exists());
    }
    assert!(!shortcuts.handle_key(&stroke("1", PRIMARY), true));
    assert!(!shortcuts.handle_key(&stroke("escape", PLAIN), false));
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
    assert!(shortcuts.command(Command::Swap));
    let mut loaded = config.open();
    assert_eq!(loaded.lookup(&note), Some(Action::NewTerminal));
    assert_eq!(loaded.lookup(&terminal), Some(Action::NewNote));
    let before = fs::read(config.path()).unwrap();

    assert!(!loaded.command(Command::Reset(Action::NewTerminal)));
    assert!(matches!(
        &loaded.page,
        Page::Conflict(Conflict {
            other: Action::NewNote,
            ..
        })
    ));
    assert!(!loaded.handle_key(&stroke("escape", PLAIN), false));
    assert_eq!(fs::read(config.path()).unwrap(), before);
    assert_eq!(loaded.lookup(&terminal), Some(Action::NewNote));

    loaded.command(Command::Reset(Action::NewTerminal));
    assert!(loaded.handle_key(&stroke("enter", PLAIN), false));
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

    assert!(shortcuts.command(Command::Clear(Action::Move)));
    assert!(!record(&mut shortcuts, Action::Move, &terminal));
    assert!(shortcuts.command(Command::Swap));
    let loaded = config.open();
    assert_eq!(loaded.lookup(&terminal), Some(Action::Move));
    assert_eq!(loaded.display(Action::NewTerminal), None);
}

#[test]
fn failed_atomic_replace_keeps_live_bindings_and_removes_its_temp_file() {
    let config = Config::new();
    fs::create_dir(config.path()).unwrap();
    let mut shortcuts = config.open();
    assert!(!shortcuts.command(Command::Clear(Action::NewNote)));
    assert!(
        shortcuts
            .error
            .as_ref()
            .is_some_and(|error| error.starts_with("Could not save"))
    );
    assert_eq!(
        shortcuts.lookup(&stroke("n", PRIMARY)),
        Some(Action::NewNote)
    );
    let files: Vec<_> = fs::read_dir(&config.0)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files, [config.path()]);
}
