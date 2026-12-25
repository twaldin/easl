//! What a person has set: `settings.json` in the app's config directory.
//!
//! The file is theirs to edit. The Settings window changes one key at a time and keeps the rest,
//! also keys this version does not know. The app follows the file while it runs.

use crate::{
    ghostty::{self, Ghostty, Places},
    palette::{self, INK, SELECTED_TEXT, SLOTS, TILE, Theme},
};
use gpui::SharedString;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, PoisonError, RwLock},
};

const FILE: &str = "settings.json";
const BYTES: u64 = 1 << 20;

#[cfg(target_os = "macos")]
const MONO: &str = "Menlo";
#[cfg(target_os = "windows")]
const MONO: &str = "Consolas";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const MONO: &str = "JetBrains Mono";
#[cfg(any(target_os = "macos", target_os = "windows"))]
const UI: &str = ".SystemUIFont";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const UI: &str = "Inter";

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Settings {
    pub(crate) theme: Theme,
    pub(crate) accent: Accent,
    /// Colors in place of the theme's own, as `#rrggbb`, by the names in [`SLOTS`].
    pub(crate) colors: BTreeMap<String, String>,
    pub(crate) ui_font: Option<SharedString>,
    /// Code, diffs, and a terminal with no font of its own.
    pub(crate) mono_font: Option<SharedString>,
    pub(crate) terminal: Terminal,
    pub(crate) prompt_bar: PromptBar,
    pub(crate) work_panel: WorkPanel,
    pub(crate) footer: Footer,
    /// Looks for a new version once a day, unless `false`.
    pub(crate) updates: Option<bool>,
    /// Answers what agents ask of the app that shows their board, unless `false`.
    pub(crate) serve_agents: Option<bool>,
    /// The file these came from, with the keys that this version does not know.
    #[serde(skip)]
    file: Map<String, Value>,
    /// What Ghostty is set to, for a dark theme and for a light one.
    #[serde(skip)]
    ghostty: Arc<[Ghostty; 2]>,
    #[serde(skip)]
    pub(crate) terminal_colors: Arc<TerminalColors>,
}

/// What the file says of terminals, and Ghostty's config where it says nothing.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Terminal {
    /// Takes from Ghostty what the file leaves out.
    ghostty: bool,
    pub(crate) font: Option<SharedString>,
    /// Ghostty's fonts for what `font` lacks.
    #[serde(skip)]
    pub(crate) fallbacks: Vec<SharedString>,
    /// Points at 100% zoom, from 6 to 48.
    pub(crate) font_size: f32,
    pub(crate) cursor: Cursor,
    /// Puts a selection on the clipboard as it is made.
    pub(crate) copy_on_select: bool,
    /// Lets a program in a terminal set the clipboard (OSC 52).
    pub(crate) clipboard_write: bool,
    /// The 16 ANSI colors as `#rrggbb`, from black to bright white. Fewer change the first ones.
    colors: Vec<String>,
    foreground: Option<String>,
    background: Option<String>,
    cursor_color: Option<String>,
    selection_background: Option<String>,
}

impl Default for Terminal {
    fn default() -> Self {
        Self {
            ghostty: true,
            font: None,
            fallbacks: Vec::new(),
            font_size: 13.,
            cursor: Cursor::default(),
            copy_on_select: false,
            clipboard_write: true,
            colors: Vec::new(),
            foreground: None,
            background: None,
            cursor_color: None,
            selection_background: None,
        }
    }
}

/// The colors that terminals are drawn in: each an RGB, or a slot of the theme.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TerminalColors {
    pub(crate) ink: u32,
    pub(crate) paper: u32,
    pub(crate) cursor: u32,
    pub(crate) selection: u32,
    /// The color of selected text, unless it keeps its own.
    pub(crate) selected: Option<u32>,
    /// Those that programs name by number.
    numbered: [u32; 256],
}

impl Default for TerminalColors {
    fn default() -> Self {
        Self::of(&Terminal::default(), &Ghostty::default())
    }
}

impl TerminalColors {
    fn of(terminal: &Terminal, ghostty: &Ghostty) -> Self {
        let mut numbered = std::array::from_fn(|n| {
            let part = |value: usize| if value == 0 { 0 } else { 55 + value as u32 * 40 };
            match n {
                0..=15 => palette::ANSI[n],
                16..=231 => part((n - 16) / 36) << 16 | part((n - 16) / 6 % 6) << 8 | part((n - 16) % 6),
                _ => (8 + (n as u32 - 232) * 10) * 0x10101,
            }
        });
        for &(n, color) in &ghostty.palette {
            numbered[usize::from(n)] = color;
        }
        for (color, set) in numbered.iter_mut().zip(&terminal.colors).take(16) {
            *color = hex(set).unwrap_or(*color);
        }
        let set = |own: &Option<String>, other| own.as_deref().and_then(hex).or(other);
        let ink = set(&terminal.foreground, ghostty.foreground);
        let paper = set(&terminal.background, ghostty.background);
        let own = (ink.unwrap_or(INK), paper.unwrap_or(TILE));
        let (selection, selected) = match set(&terminal.selection_background, ghostty.selection_background) {
            Some(color) => (color, ghostty.selection_foreground.filter(|_| terminal.selection_background.is_none())),
            // As Ghostty does. The theme's own is made for the theme's ink.
            None if ink.is_some() || paper.is_some() => (own.0, Some(own.1)),
            None => (SELECTED_TEXT, None),
        };
        Self {
            ink: own.0,
            paper: own.1,
            cursor: set(&terminal.cursor_color, ghostty.cursor_color).unwrap_or(own.0),
            selection,
            selected,
            numbered,
        }
    }

    pub(crate) fn color(&self, color: vt100::Color, default: u32) -> u32 {
        match color {
            vt100::Color::Default => default,
            vt100::Color::Idx(n) => self.numbered[usize::from(n)],
            vt100::Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
        }
    }
}

impl Settings {
    fn ghostty(&self) -> &Ghostty {
        &self.ghostty[usize::from(self.theme == Theme::Paper)]
    }

    /// What `key` types in a terminal in place of its own text, if Ghostty binds it to something.
    pub(crate) fn typed(&self, key: &gpui::Keystroke, shift: bool) -> Option<&[u8]> {
        self.ghostty().typed(key, shift)
    }

    /// Fills in what the file leaves out of `terminal`.
    fn take(&mut self, ghostty: Arc<[Ghostty; 2]>) {
        self.ghostty = ghostty;
        let from = &self.ghostty[usize::from(self.theme == Theme::Paper)];
        let own = self.file.get("terminal").and_then(Value::as_object);
        let left = |key: &str| own.is_none_or(|own| own.get(key).is_none_or(Value::is_null));
        let terminal = &mut self.terminal;
        if left("font") && let Some((font, more)) = from.fonts.split_first() {
            (terminal.font, terminal.fallbacks) = (Some(font.clone()), more.to_vec());
        }
        if left("cursor") {
            terminal.cursor = from.cursor.unwrap_or(terminal.cursor);
        }
        if left("copyOnSelect") {
            terminal.copy_on_select = from.copy_on_select.unwrap_or(terminal.copy_on_select);
        }
        if left("clipboardWrite") {
            terminal.clipboard_write = from.clipboard_write.unwrap_or(terminal.clipboard_write);
        }
        self.terminal_colors = Arc::new(TerminalColors::of(terminal, from));
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Cursor {
    #[default]
    Block,
    Bar,
    Underline,
}

/// The color of what is selected, recommended or at work, when `colors` has no `accent`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Accent {
    #[default]
    Blue,
    Teal,
    Green,
    Orange,
    Red,
    Violet,
    Gray,
}

impl Accent {
    pub(crate) const ALL: [Self; 7] =
        [Self::Blue, Self::Teal, Self::Green, Self::Orange, Self::Red, Self::Violet, Self::Gray];

    pub(crate) const fn color(self, theme: Theme) -> u32 {
        let (dark, light) = match self {
            Self::Blue => (Theme::Graphite.color(palette::ACCENT), Theme::Paper.color(palette::ACCENT)),
            Self::Teal => (0x22c3b4, 0x0a6660),
            Self::Green => (0x3ecf6b, 0x1c6e2e),
            Self::Orange => (0xff9838, 0x8f4700),
            Self::Red => (0xff6b60, 0xb3261e),
            Self::Violet => (0xa98bff, 0x6a35b8),
            Self::Gray => (0xd6d6d6, 0x404040),
        };
        if matches!(theme, Theme::Paper) { light } else { dark }
    }
}

/// How much the footer shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Footer {
    /// One row, with the menus behind a button.
    #[default]
    Slim,
    /// Two rows, with every menu, the revision and how much of the board is in view.
    Full,
}

/// When the prompt bar shows below the board.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PromptBar {
    /// While a prompt has a target, holds text or mentions, or has the keys.
    #[default]
    Auto,
    Always,
}

/// The work panel as its user arranged it. The app writes these itself.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct WorkPanel {
    pub(crate) open: bool,
    /// From 280 to 800 px.
    pub(crate) width: f32,
    pub(crate) side: Side,
    /// Sections by ID. Those that it leaves out come after, as their feeds print them.
    pub(crate) order: Vec<String>,
    pub(crate) hidden: Vec<String>,
    pub(crate) folded: Vec<String>,
    /// Groups of rows, which start folded, by section and ID, such as `prs/repo:easl`.
    pub(crate) unfolded: Vec<String>,
}

impl Default for WorkPanel {
    fn default() -> Self {
        Self {
            open: false,
            width: 380.,
            side: Side::default(),
            order: Vec::new(),
            hidden: Vec::new(),
            folded: Vec::new(),
            unfolded: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Side {
    #[default]
    Right,
    Left,
}

static CURRENT: LazyLock<RwLock<Arc<Settings>>> = LazyLock::new(Default::default);

/// The settings now.
pub(crate) fn get() -> Arc<Settings> {
    CURRENT.read().unwrap_or_else(PoisonError::into_inner).clone()
}

pub(crate) fn mono() -> SharedString {
    get().mono_font.clone().unwrap_or(SharedString::new_static(MONO))
}

pub(crate) fn ui_font() -> SharedString {
    get().ui_font.clone().unwrap_or(SharedString::new_static(UI))
}

/// The app's own fonts, as Linux has no one system font: each one's file, family, weight, style and bytes.
#[cfg(target_os = "linux")]
pub(crate) const FONTS: [(&str, &str, u16, &str, &[u8]); 8] = [
    ("Inter-Regular.ttf", UI, 400, "normal", include_bytes!("../assets/fonts/Inter-Regular.ttf")),
    ("Inter-Medium.ttf", UI, 500, "normal", include_bytes!("../assets/fonts/Inter-Medium.ttf")),
    ("Inter-SemiBold.ttf", UI, 600, "normal", include_bytes!("../assets/fonts/Inter-SemiBold.ttf")),
    ("JetBrainsMono-Regular.ttf", MONO, 400, "normal", include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf")),
    ("JetBrainsMono-Bold.ttf", MONO, 700, "normal", include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf")),
    ("JetBrainsMono-Italic.ttf", MONO, 400, "italic", include_bytes!("../assets/fonts/JetBrainsMono-Italic.ttf")),
    ("JetBrainsMono-BoldItalic.ttf", MONO, 700, "italic", include_bytes!("../assets/fonts/JetBrainsMono-BoldItalic.ttf")),
    // The icons of prompts, status lines and file lists, for the fonts that lack them.
    ("SymbolsNerdFont-Regular.ttf", "Symbols Nerd Font", 400, "normal", include_bytes!("../assets/fonts/SymbolsNerdFont-Regular.ttf")),
];
#[cfg(not(target_os = "linux"))]
pub(crate) const FONTS: [(&str, &str, u16, &str, &[u8]); 0] = [];

#[cfg(target_os = "linux")]
pub(crate) fn add_fonts(cx: &gpui::App) {
    if let Err(error) = cx.text_system().add_fonts(FONTS.map(|(.., bytes)| std::borrow::Cow::Borrowed(bytes)).to_vec()) {
        eprintln!("easl-desktop: the app's own fonts: {error:#}");
    }
}

/// A `#rrggbb` color.
pub(crate) fn hex(text: &str) -> Option<u32> {
    let digits = text.strip_prefix('#')?;
    (digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(digits, 16).ok())?
}

/// The settings that a file says, blocking only as `ghostty` does, which reads Ghostty's.
fn parse(bytes: &[u8], ghostty: impl FnOnce() -> Arc<[Ghostty; 2]>) -> Result<Settings, String> {
    let mut settings: Settings = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    settings.file = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    for (name, color) in &settings.colors {
        if !SLOTS.iter().any(|(slot, _)| slot == name) {
            return Err(format!("no color named {name}"));
        }
        if hex(color).is_none() {
            return Err(format!("{name}: {color} is not #rrggbb"));
        }
    }
    let terminal = &settings.terminal;
    let single = [
        ("foreground", &terminal.foreground), ("background", &terminal.background),
        ("cursorColor", &terminal.cursor_color), ("selectionBackground", &terminal.selection_background),
    ];
    let colors = terminal.colors.iter().map(|color| ("colors", color))
        .chain(single.into_iter().filter_map(|(name, color)| Some((name, color.as_ref()?))));
    if let Some((name, color)) = { colors }.find(|(_, color)| hex(color).is_none()) {
        return Err(format!("terminal.{name}: {color} is not #rrggbb"));
    }
    if !(6. ..=48.).contains(&settings.terminal.font_size) {
        return Err("terminal.fontSize is not from 6 to 48".into());
    }
    let ghostty = if settings.terminal.ghostty { ghostty() } else { Arc::default() };
    settings.take(ghostty);
    Ok(settings)
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    match fs::metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(b"{}".to_vec()),
        Ok(meta) if meta.len() > BYTES => Err("the file is over 1 MB".into()),
        _ => fs::read(path).map_err(|error| error.to_string()),
    }
}

/// Reads the settings in `dir`, and Ghostty's in `places`, blocking. On an error the current ones stay.
pub(crate) fn load(dir: &Path, places: &Places) -> Result<Settings, String> {
    parse(&read(&dir.join(FILE))?, || Arc::new(ghostty::read(places))).map_err(|error| format!("{FILE}: {error}"))
}

/// Makes `settings` the current ones, on the UI thread. Returns whether anything changed.
pub(crate) fn install(settings: Settings) -> bool {
    let changed = settings.colors.iter().filter_map(|(name, color)| {
        let (_, slot) = SLOTS.iter().find(|(slot, _)| slot == name)?;
        Some((*slot, hex(color)?))
    });
    let accent = (palette::ACCENT, settings.accent.color(settings.theme));
    let colors = palette::show(settings.theme, std::iter::once(accent).chain(changed));
    let mut current = CURRENT.write().unwrap_or_else(PoisonError::into_inner);
    let new = **current != settings;
    if new {
        if (&current.ui_font, &current.mono_font) != (&settings.ui_font, &settings.mono_font) {
            palette::new_look();
        }
        *current = Arc::new(settings);
    }
    new || colors
}

/// The settings now with the value at `path`, such as `["terminal", "fontSize"]`, set or removed.
pub(crate) fn with(path: &[&str], value: Option<Value>) -> Result<Settings, String> {
    let now = get();
    parse(&changed(now.file.clone(), path, value)?, || now.ghostty.clone())
}

/// `root` with the value at `path` set or removed, as a file's bytes. Every other key keeps its
/// value.
fn changed(mut root: Map<String, Value>, path: &[&str], value: Option<Value>) -> Result<Vec<u8>, String> {
    let (last, parents) = path.split_last().ok_or("no setting named")?;
    let mut map = &mut root;
    for &name in parents {
        let next = map.entry(name).or_insert_with(|| Map::new().into());
        map = next.as_object_mut().ok_or_else(|| format!("{name} is not an object"))?;
    }
    match value {
        Some(value) => drop(map.insert((*last).into(), value)),
        None => drop(map.remove(*last)),
    }
    let mut bytes = serde_json::to_vec_pretty(&root).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Sets or removes the value at `path` in the file as it is now, blocking. Fails without a change
/// if the file cannot be read as settings.
pub(crate) fn write(dir: &Path, path: &[&str], value: Option<Value>) -> Result<Settings, String> {
    let file = dir.join(FILE);
    let ghostty = || get().ghostty.clone();
    let now = parse(&read(&file)?, ghostty).map_err(|error| format!("{FILE}: {error}"))?;
    let bytes = changed(now.file, path, value)?;
    let settings = parse(&bytes, ghostty)?;
    fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    crate::viewer::atomic_private_write(&file, dir, &bytes).map_err(|error| error.to_string())?;
    Ok(settings)
}

/// The settings file, made empty if there is none, blocking.
pub(crate) fn ensure_file(dir: &Path) -> io::Result<PathBuf> {
    let file = dir.join(FILE);
    if !file.exists() {
        fs::create_dir_all(dir)?;
        crate::viewer::atomic_private_write(&file, dir, b"{}\n")?;
    }
    Ok(file)
}

/// Sends each time a file in `dir` is replaced, written or removed, until the receiver goes. It
/// sleeps in the kernel between changes.
#[cfg(target_os = "linux")]
pub(crate) fn watch(dir: PathBuf) -> smol::channel::Receiver<()> {
    use std::os::{fd::{AsRawFd, FromRawFd, OwnedFd}, unix::ffi::OsStrExt};
    let (changed, changes) = smol::channel::bounded(1);
    let _ = std::thread::Builder::new().name("easl-settings".into()).spawn(move || {
        let _ = fs::create_dir_all(&dir);
        let Ok(name) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return };
        // SAFETY: a new descriptor that nothing else owns, or -1.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 {
            return;
        }
        // SAFETY: `fd` is open and owned by this thread alone.
        let inotify = unsafe { OwnedFd::from_raw_fd(fd) };
        let mask = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM | libc::IN_DELETE;
        // SAFETY: `name` is a C string that outlives the call.
        if unsafe { libc::inotify_add_watch(inotify.as_raw_fd(), name.as_ptr(), mask) } < 0 {
            return;
        }
        let mut events = [0_u8; 4096];
        loop {
            // SAFETY: the buffer is writable for its whole length.
            let n = unsafe { libc::read(inotify.as_raw_fd(), events.as_mut_ptr().cast(), events.len()) };
            if n <= 0 || changed.is_closed() {
                return;
            }
            let _ = changed.try_send(());
        }
    });
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_change_keeps_every_other_key_and_a_broken_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path(), &Places::at(dir.path())), Ok(Settings::default()));
        fs::write(dir.path().join(FILE), r#"{"later":{"a":[1]},"terminal":{"cursor":"bar"}}"#).unwrap();
        let settings = write(dir.path(), &["terminal", "fontSize"], Some(json!(15))).unwrap();
        assert_eq!((settings.terminal.cursor, settings.terminal.font_size), (Cursor::Bar, 15.));
        let file: Value = serde_json::from_slice(&fs::read(dir.path().join(FILE)).unwrap()).unwrap();
        assert_eq!(file, json!({"later": {"a": [1]}, "terminal": {"cursor": "bar", "fontSize": 15}}));
        assert_eq!(write(dir.path(), &["terminal", "fontSize"], None).unwrap().terminal.font_size, 13.);

        fs::write(dir.path().join(FILE), r#"{"theme": "graphite","#).unwrap();
        assert!(write(dir.path(), &["theme"], Some(json!("black"))).is_err());
        assert_eq!(fs::read(dir.path().join(FILE)).unwrap(), br#"{"theme": "graphite","#);
    }

    #[test]
    fn every_accent_reads_as_text_and_as_a_ring_on_every_theme() {
        for theme in Theme::ALL {
            for accent in Accent::ALL {
                for surface in [palette::BOARD, palette::PANEL, palette::TILE, palette::FLOATING, palette::RAISED, palette::HIGHLIGHT] {
                    let ratio = palette::contrast(accent.color(theme), theme.color(surface));
                    assert!(ratio >= 4.5, "{theme:?} {accent:?}: {ratio:.2}:1");
                }
            }
        }
    }

    #[test]
    fn a_value_that_cannot_be_shown_is_refused_by_name() {
        for (text, named) in [
            (r##"{"colors":{"boat":"#000000"}}"##, "boat"),
            (r#"{"colors":{"board":"black"}}"#, "board"),
            (r##"{"terminal":{"colors":["#00000"]}}"##, "terminal.colors"),
            (r#"{"terminal":{"background":"white"}}"#, "terminal.background"),
            (r#"{"terminal":{"fontSize":4}}"#, "terminal.fontSize"),
        ] {
            assert!(parse(text.as_bytes(), Arc::default).unwrap_err().contains(named), "{text}");
        }
    }

    #[test]
    fn a_terminal_takes_from_ghostty_what_the_file_leaves_out() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("themes")).unwrap();
        fs::write(dir.path().join("config"), concat!(
            "font-family = Some Mono\nfont-family = Some Icons\nfont-size = 24\ntheme = light:Day,dark:Night\n",
            "cursor-style = bar\ncopy-on-select = clipboard\nclipboard-write = deny\nkeybind = shift+enter=text:\\n\n",
        )).unwrap();
        fs::write(dir.path().join("themes/Night"), "palette = 1=#ff0000\npalette = 2=#00ff00\nbackground = #101010\n").unwrap();
        fs::write(dir.path().join("themes/Day"), "background = #fafafa\nforeground = #202020\n").unwrap();
        let settings = |file: &str| {
            fs::write(dir.path().join(FILE), file).unwrap();
            load(dir.path(), &Places::at(dir.path())).unwrap()
        };
        let color = |settings: &Settings, n| settings.terminal_colors.color(vt100::Color::Idx(n), 0);
        let enter = gpui::Keystroke::parse("shift-enter").unwrap();

        let all = settings("{}");
        let Terminal { font, fallbacks, font_size, cursor, copy_on_select, clipboard_write, .. } = &all.terminal;
        assert_eq!((font.as_deref(), fallbacks.as_slice()), (Some("Some Mono"), &["Some Icons".into()][..]));
        assert_eq!((*font_size, *cursor, *copy_on_select, *clipboard_write), (13., Cursor::Bar, true, false));
        assert_eq!((color(&all, 1), color(&all, 2), color(&all, 3)), (0xff0000, 0x00ff00, palette::ANSI[3]));
        assert_eq!((all.terminal_colors.ink, all.terminal_colors.paper), (INK, 0x101010));
        assert_eq!(all.typed(&enter, true), Some(&b"\n"[..]));
        let light = settings(r#"{"theme":"paper"}"#).terminal_colors;
        assert_eq!((light.ink, light.paper, light.cursor), (0x202020, 0xfafafa, 0x202020));
        assert_eq!((light.selection, light.selected), (0x202020, Some(0xfafafa)));

        let own = settings(r##"{"terminal":{"font":"Mine","cursor":"block","copyOnSelect":false,"clipboardWrite":true,
            "colors":["#010101","#020202"],"background":"#030303"}}"##);
        assert_eq!((own.terminal.font.as_deref(), own.terminal.fallbacks.len()), (Some("Mine"), 0));
        assert_eq!((own.terminal.cursor, own.terminal.copy_on_select, own.terminal.clipboard_write), (Cursor::Block, false, true));
        assert_eq!((color(&own, 1), color(&own, 2), own.terminal_colors.paper), (0x020202, 0x00ff00, 0x030303));

        let off = settings(r#"{"terminal":{"ghostty":false}}"#);
        assert_eq!(off.terminal, Terminal { ghostty: false, ..Terminal::default() });
        assert_eq!((&*off.terminal_colors, off.typed(&enter, true)), (&TerminalColors::default(), None));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_change_to_the_file_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let changes = watch(dir.path().join("easl"));
        let seen = (0..50).any(|_| {
            write(&dir.path().join("easl"), &["theme"], Some(json!("black"))).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            changes.try_recv().is_ok()
        });
        assert!(seen);
    }
}
