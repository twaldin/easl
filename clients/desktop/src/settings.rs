//! What a person has set: `settings.json` in the app's config directory.
//!
//! The file is theirs to edit. The Settings window changes one key at a time and keeps the rest,
//! also keys this version does not know. The app follows the file while it runs.

use crate::{
    ghostty::{self, Ghostty, Places},
    palette::{self, BLACK, Colors, GRAPHITE, INK, PAPER, SELECTED_TEXT, SLOTS, TILE},
    themes::{self, Named, Seeds},
};
use gpui::SharedString;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, PoisonError, RwLock},
    time::Duration,
};

const FILE: &str = "settings.json";
const BYTES: u64 = 1 << 20;
const RECOVERY: &str = ".easl-recovery";
const LAST_GOOD: &str = "settings.json";
const SNAPSHOT_BYTES: u64 = BYTES + (1 << 17);
const APPEARANCE: &[&str] = &["theme", "custom", "accent", "colors", "uiFont", "monoFont", "workPanel", "promptBar", "promptAppearance", "footer", "tileBar"];

#[cfg(target_os = "macos")]
pub(crate) const MONO: &str = "Menlo";
#[cfg(target_os = "windows")]
pub(crate) const MONO: &str = "Consolas";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) const MONO: &str = "JetBrains Mono";
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) const UI: &str = ".SystemUIFont";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) const UI: &str = "Inter";

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Settings {
    /// The name of one of the [`THEMES`], [`CUSTOM`], or that of a file. Without one it is the first.
    theme: Option<SharedString>,
    /// The theme named [`CUSTOM`].
    pub(crate) custom: Option<Seeds>,
    /// In place of the theme's own.
    pub(crate) accent: Option<Accent>,
    /// Colors in place of the theme's own, as `#rrggbb`, by the names in [`SLOTS`].
    colors: BTreeMap<String, String>,
    pub(crate) ui_font: Option<SharedString>,
    /// Code, diffs, and a terminal with no font of its own.
    pub(crate) mono_font: Option<SharedString>,
    pub(crate) terminal: Terminal,
    pub(crate) prompt_bar: PromptBar,
    pub(crate) prompt_appearance: PromptAppearance,
    /// One tick per tile above the prompt bar, which steps through the board like slides.
    pub(crate) tile_bar: bool,
    pub(crate) tile_key_repeat: KeyRepeat,
    pub(crate) work_panel: WorkPanel,
    pub(crate) footer: Footer,
    /// Puts new versions in this one's place by itself, unless `false`.
    pub(crate) updates: Option<bool>,
    /// Answers what agents ask of the app that shows their board, unless `false`.
    pub(crate) serve_agents: Option<bool>,
    /// Leaves the easld that the app started serving boards here after the app has quit. Not on
    /// Windows.
    pub(crate) keep_serving: bool,
    /// The folders whose boards keep no pictures of pages on this machine.
    pub(crate) no_pictures: Vec<PathBuf>,
    /// The file these came from, with the keys that this version does not know.
    #[serde(skip)]
    file: Map<String, Value>,
    /// What Ghostty is set to, for a dark theme and for a light one.
    #[serde(skip)]
    ghostty: Arc<[Ghostty; 2]>,
    /// The themes that come from files.
    #[serde(skip)]
    pub(crate) themes: Arc<Vec<Named>>,
    #[serde(skip)]
    pub(crate) look: Look,
    #[serde(skip)]
    pub(crate) terminal_colors: Arc<TerminalColors>,
    #[serde(skip)]
    pub(crate) recovery: Option<SharedString>,
}

/// The app's own themes, by the name in the file.
pub(crate) const THEMES: [(&str, &Colors); 3] = [("graphite", &GRAPHITE), ("black", &BLACK), ("paper", &PAPER)];
/// The theme that `custom` in the file makes.
pub(crate) const CUSTOM: &str = "custom";

/// What the theme comes to, with what the file sets in place of its own.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Look {
    pub(crate) colors: Colors,
    pub(crate) corners: f32,
    /// What it was made from, if not one of [`THEMES`].
    pub(crate) seeds: Option<Seeds>,
}

impl Look {
    /// What a custom theme starts from.
    pub(crate) fn seeds(&self) -> Seeds {
        let color = |slot| palette::css(self.colors[palette::index(slot)]);
        self.seeds.clone().unwrap_or_else(|| {
            Seeds { background: color(palette::BOARD), accent: color(palette::ACCENT), corners: self.corners, ..Seeds::default() }
        })
    }
}

impl Default for Look {
    fn default() -> Self {
        Self { colors: GRAPHITE, corners: palette::CORNER, seeds: None }
    }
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
            font_size: 14.,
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
        Self::of(&Terminal::default(), &Ghostty::default(), None)
    }
}

impl TerminalColors {
    /// `terminal` goes first, then a theme made from `seeds`, whose background is a terminal's too,
    /// and then Ghostty.
    fn of(terminal: &Terminal, ghostty: &Ghostty, seeds: Option<&Seeds>) -> Self {
        let mut numbered = std::array::from_fn(|n| {
            let part = |value: usize| if value == 0 { 0 } else { 55 + value as u32 * 40 };
            match n {
                0..=15 => palette::ANSI[n],
                16..=231 => part((n - 16) / 36) << 16 | part((n - 16) / 6 % 6) << 8 | part((n - 16) % 6),
                _ => (8 + (n as u32 - 232) * 10) * 0x10101,
            }
        });
        let themed = |n: u8| {
            let slot = palette::ANSI.get(usize::from(n)).map(|&slot| SLOTS[palette::index(slot)].0);
            seeds.zip(slot).is_some_and(|(seeds, name)| seeds.colors.contains_key(name))
        };
        for &(n, color) in ghostty.palette.iter().filter(|(n, _)| !themed(*n)) {
            numbered[usize::from(n)] = color;
        }
        for (color, set) in numbered.iter_mut().zip(&terminal.colors).take(16) {
            *color = hex(set).unwrap_or(*color);
        }
        let set = |own: &Option<String>, other: Option<u32>| {
            own.as_deref().and_then(hex).or(other.filter(|_| seeds.is_none()))
        };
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
    /// The name of the theme.
    pub(crate) fn theme(&self) -> &str {
        self.theme.as_deref().unwrap_or(THEMES[0].0)
    }

    fn light(&self) -> bool {
        palette::is_light(self.look.colors[palette::index(TILE)])
    }

    fn ghostty(&self) -> &Ghostty {
        &self.ghostty[usize::from(self.light())]
    }

    /// What the theme named in the file comes to, and why there is none.
    fn dress(&mut self) -> Result<(), String> {
        let name = self.theme();
        self.look = if let Some((_, colors)) = THEMES.iter().find(|(own, _)| *own == name) {
            let mut look = Look { colors: **colors, ..Look::default() };
            if let Some(accent) = self.accent {
                look.colors[palette::index(palette::ACCENT)] = accent.color(palette::is_light(colors[palette::index(TILE)]));
            }
            look
        } else {
            let mut seeds = if name == CUSTOM {
                self.custom.clone().unwrap_or_default()
            } else {
                let named = self.themes.iter().find(|theme| theme.name == name).ok_or_else(|| format!("no theme named {name}"))?;
                named.theme.as_ref().map_err(|error| format!("themes/{name}.json: {error}"))?.0.clone()
            };
            if let Some(accent) = self.accent {
                seeds.accent = palette::css(accent.color(seeds.light()));
            }
            Look { colors: seeds.derive(), corners: seeds.corners, seeds: Some(seeds) }
        };
        for (slot, color) in named_colors(&self.colors)? {
            self.look.colors[palette::index(slot)] = color;
        }
        Ok(())
    }

    /// What `key` types in a terminal in place of its own text, if Ghostty binds it to something.
    pub(crate) fn typed(&self, key: &gpui::Keystroke, shift: bool) -> Option<&[u8]> {
        self.ghostty().typed(key, shift)
    }

    /// Fills in what the file leaves out of `terminal`.
    fn take(&mut self, ghostty: Arc<[Ghostty; 2]>) {
        self.ghostty = ghostty;
        let from = &self.ghostty[usize::from(self.light())];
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
        self.terminal_colors = Arc::new(TerminalColors::of(terminal, from, self.look.seeds.as_ref()));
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Accent {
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

    /// Its color on a dark theme, or on a light one.
    pub(crate) const fn color(self, on_light: bool) -> u32 {
        let (dark, light) = match self {
            Self::Blue => (GRAPHITE[palette::index(palette::ACCENT)], PAPER[palette::index(palette::ACCENT)]),
            Self::Teal => (0x22c3b4, 0x0a6660),
            Self::Green => (0x3ecf6b, 0x1c6e2e),
            Self::Orange => (0xff9838, 0x8f4700),
            Self::Red => (0xff6b60, 0xb3261e),
            Self::Violet => (0xa98bff, 0x6a35b8),
            Self::Gray => (0xd6d6d6, 0x404040),
        };
        if on_light { light } else { dark }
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

/// When the prompt bar shows on the board.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PromptBar {
    /// While a prompt has a target, holds text or mentions, or has the keys.
    #[default]
    Auto,
    Always,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PromptEdge {
    Top,
    #[default]
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct PromptAppearance {
    pub(crate) max_width: u16,
    pub(crate) corners: Option<u8>,
    pub(crate) edge: PromptEdge,
}

impl Default for PromptAppearance {
    fn default() -> Self { Self { max_width: 760, corners: None, edge: PromptEdge::Bottom } }
}

/// How fast a held key goes on through the tiles or the zoom levels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum KeyRepeat {
    Off,
    Slow,
    #[default]
    Medium,
    Fast,
}

impl KeyRepeat {
    /// The least time between two steps of a held key, unless it takes only one.
    pub(crate) const fn every(self) -> Option<Duration> {
        match self {
            Self::Off => None,
            Self::Slow => Some(Duration::from_millis(400)),
            Self::Medium => Some(Duration::from_millis(200)),
            Self::Fast => Some(Duration::from_millis(100)),
        }
    }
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
pub(crate) const FONTS: [(&str, &str, u16, &str, &[u8]); 9] = [
    ("Inter-Regular.ttf", UI, 400, "normal", include_bytes!("../assets/fonts/Inter-Regular.ttf")),
    ("Inter-Italic.ttf", UI, 400, "italic", include_bytes!("../assets/fonts/Inter-Italic.ttf")),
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

/// Each color of `colors` with the slot that its name is of.
pub(crate) fn named_colors(colors: &BTreeMap<String, String>) -> Result<Vec<(u32, u32)>, String> {
    colors.iter().map(|(name, color)| {
        let (_, slot) = SLOTS.iter().find(|(slot, _)| slot == name).ok_or_else(|| format!("no color named {name}"))?;
        Ok((*slot, hex(color).ok_or_else(|| format!("{name}: {color} is not #rrggbb"))?))
    }).collect()
}

/// The settings that a file says, with `themes` from files, blocking only as `ghostty` does, which
/// reads Ghostty's.
fn parse(bytes: &[u8], themes: Arc<Vec<Named>>, ghostty: impl FnOnce() -> Arc<[Ghostty; 2]>) -> Result<Settings, String> {
    let mut settings: Settings = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    settings.file = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    settings.themes = themes;
    if let Some(custom) = &settings.custom {
        custom.checked().map_err(|error| format!("custom.{error}"))?;
    }
    if !(320..=1200).contains(&settings.prompt_appearance.max_width) {
        return Err("promptAppearance.maxWidth is not from 320 to 1200".into());
    }
    if settings.prompt_appearance.corners.is_some_and(|corners| corners > 32) {
        return Err("promptAppearance.corners is not from 0 to 32".into());
    }
    settings.dress()?;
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

fn config_open_options() -> fs::OpenOptions {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A file replaced with a FIFO must not make an open wait for a writer.
        options.custom_flags(libc::O_NONBLOCK);
    }
    options
}

pub(crate) fn read_config(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => fs::metadata(path)?,
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    if meta.len() > limit {
        return Err(io::Error::other("file is too large"));
    }
    let file = config_open_options().open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("file is too large"));
    }
    Ok(Some(bytes))
}

pub(crate) fn config_lock(path: &Path) -> io::Result<fs::File> {
    // On NFS an exclusive flock needs a writable file descriptor.
    let mut options = config_open_options();
    options.write(true);
    let lock = match options.open(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(path.parent().unwrap())?;
            options.create(true).truncate(false).open(path)?
        }
        result => result?,
    };
    if !lock.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    lock.lock()?;
    Ok(lock)
}

pub(crate) fn recovery_result<T>(path: &Path, result: Result<T, impl std::fmt::Display>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            eprintln!("easl-desktop: {}: {error}", path.display());
            None
        }
    }
}

pub(crate) fn remember(path: &Path, limit: u64, bytes: &[u8]) -> io::Result<()> {
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("configuration is too large"));
    }
    if read_config(path, limit).ok().flatten().as_deref() != Some(bytes) {
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir)?;
        crate::viewer::atomic_private_write(path, dir, bytes)?;
    }
    Ok(())
}

pub(crate) fn forget(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(crate) fn recovery_dir(file: &Path) -> PathBuf {
    file.parent().unwrap().join(RECOVERY)
}

/// Move the draft itself, including a broken symlink, without following it.
pub(crate) fn replace_preserving_draft(path: &Path, replace: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let draft = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return replace(),
        Err(error) => return Err(error),
        Ok(_) => {
            let root = recovery_dir(path);
            fs::create_dir_all(&root)?;
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
            let folder = root.join(format!("draft-{stamp}-{}", std::process::id()));
            fs::create_dir(&folder)?;
            let draft = folder.join(path.file_name().unwrap());
            if let Err(error) = fs::rename(path, &draft) {
                let _ = fs::remove_dir(folder);
                return Err(error);
            }
            draft
        }
    };
    if let Err(error) = replace() {
        if fs::symlink_metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
            && fs::rename(&draft, path).is_ok()
        {
            let _ = fs::remove_dir(draft.parent().unwrap());
            return Err(error);
        }
        return Err(io::Error::other(format!("{error}. Draft kept at {}", draft.display())));
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
struct Snapshot<T, S = Seeds> {
    settings: T,
    theme: Option<S>,
}

fn snapshot(path: &Path) -> Result<Option<Snapshot<Box<serde_json::value::RawValue>>>, String> {
    read_config(path, SNAPSHOT_BYTES).map_err(|error| error.to_string())?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string())).transpose()
}

fn remember_settings(path: &Path, settings: &Settings) {
    let theme = if settings.theme() == CUSTOM || THEMES.iter().any(|(name, _)| *name == settings.theme()) {
        None
    } else {
        settings.themes.iter().find(|theme| theme.name == settings.theme())
            .and_then(|theme| theme.theme.as_ref().ok()).map(|(seeds, _)| seeds)
    };
    let saved = serde_json::to_vec(&Snapshot { settings: &settings.file, theme })
        .map_err(io::Error::from).and_then(|bytes| remember(path, SNAPSHOT_BYTES, &bytes));
    let _ = recovery_result(path, saved);
}

/// Reads the draft, or the last accepted settings and selected theme. Runs off the UI thread.
pub(crate) fn load(dir: &Path, places: &Places) -> Result<Settings, String> {
    let file = dir.join(FILE);
    let recovery = recovery_dir(&file);
    let last_good = recovery.join(LAST_GOOD);
    let lock = file.with_extension("lock");
    let read = || -> Result<Settings, String> {
        let guard = if [&file, &recovery, &lock].into_iter().all(|path| {
            path.symlink_metadata().is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        }) {
            None
        } else {
            recovery_result(&lock, config_lock(&lock))
        };
        let themes = Arc::new(themes::read(dir));
        let ghostty = || Arc::new(ghostty::read(places));
        let draft = read_config(&file, BYTES).map_err(|error| error.to_string());
        let error = match draft {
            // Editors can move the old file away before writing a replacement. Do not lose
            // recovery during that gap; a valid save or an explicit reset replaces the backup.
            Ok(None) => return parse(b"{}", themes, ghostty),
            Ok(Some(bytes)) => match parse(&bytes, themes.clone(), ghostty) {
                Ok(settings) => {
                    if guard.is_some() {
                        remember_settings(&last_good, &settings);
                    }
                    return Ok(settings);
                }
                Err(error) => error,
            },
            Err(error) => error,
        };
        let saved = || -> Result<Option<Settings>, String> {
            let Some(saved) = snapshot(&last_good)? else { return Ok(None) };
            let mut themes = themes.clone();
            if let Some(seeds) = saved.theme {
                let file: Settings = serde_json::from_str(saved.settings.get()).map_err(|error| error.to_string())?;
                let name = file.theme().to_owned();
                seeds.checked().map_err(|error| error.to_string())?;
                let colors = seeds.derive();
                let named = Named { name: name.into(), theme: Ok((seeds, colors)) };
                let themes = Arc::make_mut(&mut themes);
                if let Some(theme) = themes.iter_mut().find(|theme| theme.name == named.name) {
                    *theme = named;
                } else {
                    themes.push(named);
                }
            }
            parse(saved.settings.get().as_bytes(), themes, ghostty).map(Some)
        };
        let (mut settings, source) = match recovery_result(&last_good, saved()).flatten() {
            Some(settings) => (settings, "last good settings"),
            None => (parse(b"{}", themes, ghostty)?, "defaults"),
        };
        settings.recovery = Some(format!("{FILE}: {error}. Using {source}.").into());
        Ok(settings)
    };
    read().map_err(|error| format!("{FILE}: {error}"))
}

/// Makes `settings` the current ones, on the UI thread. Returns whether anything changed. Web pages
/// follow only at [`palette::new_look`] if `passing`, as while a color is dragged.
pub(crate) fn install(settings: Settings, passing: bool) -> bool {
    let colors = palette::show(&settings.look.colors, settings.look.corners);
    if colors && !passing {
        palette::new_look();
    }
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

/// Has the title bar, and the menus and panels that macOS draws, go with the theme.
pub(crate) fn dress_window(cx: &gpui::App) {
    use gpui::WindowAppearance::{Dark, Light};
    cx.set_window_appearance(Some(if palette::light() { Light } else { Dark }));
}

/// A path in the file, such as `["terminal", "fontSize"]`, and the value to set there, or none to
/// remove what is there.
pub(crate) type Change = (&'static [&'static str], Option<Value>);

/// The settings now with `changes`.
pub(crate) fn with(changes: Vec<Change>) -> Result<Settings, String> {
    let now = get();
    if let Some(error) = &now.recovery {
        return Err(error.to_string());
    }
    parse(&changed(now.file.clone(), changes)?, now.themes.clone(), || now.ghostty.clone())
}

/// `root` with `changes`, as a file's bytes. Every other key keeps its value.
fn changed(mut root: Map<String, Value>, changes: Vec<Change>) -> Result<Vec<u8>, String> {
    for (path, value) in changes {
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
    }
    let mut bytes = serde_json::to_vec_pretty(&root).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Makes `changes` in the file as it is now, blocking. Fails without one if the file cannot be read
/// as settings.
pub(crate) fn write(dir: &Path, changes: Vec<Change>) -> Result<Settings, String> {
    let file = dir.join(FILE);
    let _lock = config_lock(&file.with_extension("lock")).map_err(|error| error.to_string())?;
    let themes = Arc::new(themes::read(dir));
    let ghostty = || get().ghostty.clone();
    let read = read_config(&file, BYTES).map_err(|error| format!("{FILE}: {error}"))?;
    let now = parse(read.as_deref().unwrap_or(b"{}"), themes.clone(), ghostty).map_err(|error| format!("{FILE}: {error}"))?;
    let bytes = changed(now.file, changes)?;
    if bytes.len() as u64 > BYTES {
        return Err(format!("{FILE}: file is too large"));
    }
    let settings = parse(&bytes, themes, ghostty)?;
    crate::viewer::atomic_private_write(&file, dir, &bytes).map_err(|error| error.to_string())?;
    remember_settings(&recovery_dir(&file).join(LAST_GOOD), &settings);
    Ok(settings)
}

/// Resets appearance only. The original file and the theme files remain available to the user.
pub(crate) fn reset_appearance(dir: &Path, places: &Places) -> Result<Settings, String> {
    let file = dir.join(FILE);
    let _lock = config_lock(&file.with_extension("lock")).map_err(|error| error.to_string())?;
    let last_good = recovery_dir(&file).join(LAST_GOOD);
    let themes = Arc::new(themes::read(dir));
    let ghostty = || Arc::new(ghostty::read(places));
    let reset = |bytes: &[u8]| {
        let mut root: Map<String, Value> = serde_json::from_slice(bytes).ok()?;
        let mut removed = false;
        for key in APPEARANCE {
            removed |= root.remove(*key).is_some();
        }
        let candidate = if removed {
            let mut json = serde_json::to_vec(&root).ok()?;
            json.push(b'\n');
            Some(json)
        } else {
            None
        };
        let settings = parse(candidate.as_deref().unwrap_or(bytes), themes.clone(), ghostty).ok()?;
        Some((candidate, settings))
    };
    let draft = read_config(&file, BYTES);
    if matches!(draft, Ok(None)) {
        let _ = recovery_result(&last_good, forget(&last_good));
        return parse(b"{}", themes, ghostty);
    }
    let (replacement, settings) = if let Some(result) = draft.as_ref().ok().and_then(Option::as_deref).and_then(reset) {
        result
    } else {
        let saved = snapshot(&last_good).ok().flatten().and_then(|saved| {
            let bytes = saved.settings.get().as_bytes();
            let (replacement, settings) = reset(bytes)?;
            Some((replacement.unwrap_or_else(|| bytes.to_vec()), settings))
        });
        let (bytes, settings) = match saved {
            Some(saved) => saved,
            None => (b"{}\n".to_vec(), parse(b"{}", themes, ghostty)?),
        };
        (Some(bytes), settings)
    };
    if let Some(bytes) = replacement {
        replace_preserving_draft(&file, || crate::viewer::atomic_private_write(&file, dir, &bytes))
            .map_err(|error| format!("{FILE}: {error}"))?;
    }
    remember_settings(&last_good, &settings);
    Ok(settings)
}

/// The settings file, made empty if there is none, blocking.
pub(crate) fn ensure_file(dir: &Path) -> io::Result<PathBuf> {
    let file = dir.join(FILE);
    let _lock = config_lock(&file.with_extension("lock"))?;
    match fs::symlink_metadata(&file) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => crate::viewer::atomic_private_write(&file, dir, b"{}\n")?,
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    Ok(file)
}

#[derive(Clone, Copy)]
pub(crate) enum WatchFiles { Settings, Mods }

#[derive(Default)]
struct WatchTargets {
    themes: Option<PathBuf>,
    files: BTreeSet<PathBuf>,
}

pub(crate) struct ConfigWatch {
    native: notify::RecommendedWatcher,
    root: PathBuf,
    targets: Arc<RwLock<WatchTargets>>,
    extra: BTreeSet<PathBuf>,
}

/// Watch a linked file's directory, not its inode: atomic saves replace the inode.
fn linked_file(path: &Path) -> Option<PathBuf> {
    let target = path.parent()?.join(fs::read_link(path).ok()?);
    target.canonicalize().ok().or_else(|| Some(target.parent()?.canonicalize().ok()?.join(target.file_name()?)))
}

impl ConfigWatch {
    /// Re-resolve links after a change, without walking unrelated configuration directories.
    /// Runs off the UI thread, before reading the new configuration.
    pub(crate) fn refresh(&mut self) {
        use notify::{RecursiveMode, Watcher};
        let themes = self.root.join(themes::FOLDER).canonicalize().ok().filter(|path| path.is_dir());
        let files: BTreeSet<_> = linked_file(&self.root.join(FILE)).into_iter().chain(
            themes.iter().flat_map(|dir| fs::read_dir(dir).into_iter().flatten().flatten())
                .filter_map(|entry| {
                    let path = entry.path();
                    (path.extension()? == "json").then(|| linked_file(&path)).flatten()
                }),
        ).collect();
        let desired: BTreeSet<_> = themes.iter().map(PathBuf::as_path).chain(files.iter().filter_map(|file| file.parent()))
            .filter(|&dir| dir != self.root.as_path()).map(Path::to_path_buf).collect();
        *self.targets.write().unwrap_or_else(PoisonError::into_inner) = WatchTargets { themes, files };
        self.extra.retain(|former| {
            if desired.contains(former) { return true; }
            let _ = self.native.unwatch(former);
            false
        });
        for dir in desired {
            if !self.extra.contains(&dir) && self.native.watch(&dir, RecursiveMode::NonRecursive).is_ok() {
                self.extra.insert(dir);
            }
        }
    }
}

/// Keep the watcher with its receiver for as long as the window needs changes. No polling.
pub(crate) async fn watch(dir: PathBuf, files: WatchFiles) -> Option<(ConfigWatch, smol::channel::Receiver<()>)> {
    use notify::{Config, Event, RecursiveMode, Watcher};
    smol::unblock(move || {
        fs::create_dir_all(&dir).ok()?;
        let root = dir.canonicalize().ok()?;
        let (changed, changes) = smol::channel::bounded(1);
        let targets = Arc::new(RwLock::new(WatchTargets::default()));
        let (event_root, event_targets) = (root.clone(), targets.clone());
        let mut native = notify::RecommendedWatcher::new(move |event: notify::Result<Event>| {
            if event.is_ok_and(|event| config_changed(&event_root, files, &event_targets.read().unwrap_or_else(PoisonError::into_inner), &event)) {
                let _ = changed.try_send(());
            }
        }, Config::default().with_follow_symlinks(false)).ok()?;
        native.watch(&root, RecursiveMode::NonRecursive).ok()?;
        let mut watch = ConfigWatch { native, root, targets, extra: BTreeSet::new() };
        if matches!(files, WatchFiles::Settings) { watch.refresh(); }
        Some((watch, changes))
    }).await
}

fn config_changed(root: &Path, files: WatchFiles, targets: &WatchTargets, event: &notify::Event) -> bool {
    use notify::{EventKind, event::{AccessKind, AccessMode, ModifyKind}};
    if event.need_rescan() { return true; }
    match event.kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => {}
        EventKind::Access(_) => return false,
        EventKind::Modify(ModifyKind::Data(_)) if cfg!(target_os = "linux") => return false,
        _ => {}
    }
    let linked = event.paths.iter().any(|path| targets.files.contains(path)
        || targets.themes.as_ref().is_some_and(|dir| path == dir
            || path.parent() == Some(dir) && path.extension().is_some_and(|ext| ext == "json")));
    linked || event.paths.iter().filter_map(|path| path.strip_prefix(root).ok()).any(|relative| match files {
        WatchFiles::Settings => relative == Path::new(FILE)
            || relative == Path::new(themes::FOLDER)
            || relative.parent() == Some(Path::new(themes::FOLDER)) && relative.extension().is_some_and(|ext| ext == "json"),
        WatchFiles::Mods => relative == Path::new(".kept.json")
            || relative.parent() == Some(Path::new("")) && relative.extension().is_some_and(|ext| ext == "js")
                && !relative.file_name().is_some_and(|name| name.to_string_lossy().starts_with('.')),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn editors_reload_only_the_configuration_they_actually_changed() {
        use notify::{Event, EventKind, event::{ModifyKind, RenameMode}};
        let root = Path::new("config");
        let replace = |from: &str, to: &str| Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path(root.join(from)).add_path(root.join(to));
        let targets = WatchTargets::default();
        for path in [".settings.json.14.tmp", "settings.lock", "prompts/draft.json", "mods/palette.js", "update.json"] {
            assert!(!config_changed(root, WatchFiles::Settings, &targets, &replace("draft.tmp", path)));
        }
        for path in ["settings.json", "themes", "themes/forest.json"] {
            assert!(config_changed(root, WatchFiles::Settings, &targets, &replace("draft.tmp", path)));
        }
        for path in ["palette.js", ".kept.json"] {
            assert!(config_changed(root, WatchFiles::Mods, &targets, &replace("draft.tmp", path)));
        }
        for path in [".lock", ".kept.json.14.new", "notes.txt", ".swap.js"] {
            assert!(!config_changed(root, WatchFiles::Mods, &targets, &replace("draft.tmp", path)));
        }
    }

    async fn observed(changes: &smol::channel::Receiver<()>) -> bool {
        smol::future::race(
            async { changes.recv().await.is_ok() },
            async { smol::Timer::after(std::time::Duration::from_secs(3)).await; false },
        ).await
    }

    #[cfg(unix)]
    #[test]
    fn edits_to_a_linked_theme_folder_are_noticed() {
        let config = tempfile::tempdir().unwrap();
        let themes = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(themes.path(), config.path().join(themes::FOLDER)).unwrap();
        let theme = themes.path().join("forest.json");
        fs::write(&theme, br##"{"background":"#ffffff","accent":"#000000"}"##).unwrap();
        smol::block_on(async {
            let (_watcher, changes) = watch(config.path().to_owned(), WatchFiles::Settings).await.unwrap();
            fs::write(theme, br##"{"background":"#000000","accent":"#ffffff"}"##).unwrap();
            assert!(observed(&changes).await, "linked theme edit was not observed");
        });
    }

    #[cfg(unix)]
    #[test]
    fn retargeting_a_theme_directory_and_linked_file_keeps_edits_live() {
        let config = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        let first = config.path().join("first");
        let second = config.path().join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        let link = config.path().join(themes::FOLDER);
        let settings_file = external.path().join("prefs");
        let theme_dir = external.path().join("theme-sources");
        fs::create_dir(&theme_dir).unwrap();
        let theme_file = theme_dir.join("theme");
        for path in [&settings_file, &theme_file] { fs::write(path, b"{}").unwrap(); }
        std::os::unix::fs::symlink(first, &link).unwrap();
        std::os::unix::fs::symlink(&settings_file, config.path().join(FILE)).unwrap();
        std::os::unix::fs::symlink(&theme_file, second.join("forest.json")).unwrap();
        smol::block_on(async {
            let (mut watcher, changes) = watch(config.path().to_owned(), WatchFiles::Settings).await.unwrap();
            fs::write(&settings_file, br#"{"theme":"paper"}"#).unwrap();
            assert!(observed(&changes).await, "linked settings edit was not observed");
            let draft = config.path().join("new-link");
            std::os::unix::fs::symlink(second, &draft).unwrap();
            fs::rename(draft, &link).unwrap();
            assert!(observed(&changes).await, "retargeting the theme directory was not observed");
            watcher.refresh();
            while changes.try_recv().is_ok() {}
            fs::write(theme_file, br##"{"background":"#923132"}"##).unwrap();
            assert!(observed(&changes).await, "linked theme file edit in the new directory was not observed");
        });
    }

    #[test]
    fn a_gap_before_an_invalid_save_does_not_erase_the_last_good() {
        let config = tempfile::tempdir().unwrap();
        let places = Places::at(config.path());
        let path = config.path().join(FILE);
        fs::write(&path, br#"{"theme":"paper"}"#).unwrap();
        assert_eq!(load(config.path(), &places).unwrap().theme(), "paper");
        fs::rename(&path, path.with_extension("bak")).unwrap();
        assert_eq!(load(config.path(), &places).unwrap().theme(), "graphite");
        fs::write(&path, b"{broken").unwrap();
        let accepted = load(config.path(), &places).unwrap();
        assert_eq!(accepted.theme(), "paper");
        assert!(accepted.recovery.unwrap().contains("Using last good"));
    }

    #[test]
    fn atomic_replacement_reaches_the_running_settings_watcher() {
        let dir = tempfile::tempdir().unwrap();
        smol::block_on(async {
            let (_watcher, changes) = watch(dir.path().to_owned(), WatchFiles::Settings).await.unwrap();
            let temporary = dir.path().join(".settings.json.save");
            fs::write(&temporary, br#"{"theme":"paper"}"#).unwrap();
            fs::rename(temporary, dir.path().join(FILE)).unwrap();
            assert!(observed(&changes).await, "replacement was not observed");
        });
    }

    #[test]
    fn a_reopened_configuration_lock_can_take_an_exclusive_nfs_lock() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.lock");
        drop(config_lock(&path).unwrap());
        let mut second = config_lock(&path).unwrap();
        second.write_all(b"locked").unwrap();
    }

    #[test]
    fn a_change_keeps_every_other_key_and_a_broken_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let empty = load(dir.path(), &Places::at(dir.path())).unwrap();
        assert_eq!(Settings { themes: Arc::default(), ..empty }, Settings::default());
        fs::write(dir.path().join(FILE), r#"{"later":{"a":[1]},"terminal":{"cursor":"bar"}}"#).unwrap();
        let settings = write(dir.path(), vec![(&["terminal", "fontSize"], Some(json!(15)))]).unwrap();
        assert_eq!((settings.terminal.cursor, settings.terminal.font_size), (Cursor::Bar, 15.));
        let file: Value = serde_json::from_slice(&fs::read(dir.path().join(FILE)).unwrap()).unwrap();
        assert_eq!(file, json!({"later": {"a": [1]}, "terminal": {"cursor": "bar", "fontSize": 15}}));
        assert_eq!(write(dir.path(), vec![(&["terminal", "fontSize"], None)]).unwrap().terminal.font_size, 14.);

        fs::write(dir.path().join(FILE), r#"{"theme": "graphite","#).unwrap();
        assert!(write(dir.path(), vec![(&["theme"], Some(json!("black")))]).is_err());
        assert_eq!(fs::read(dir.path().join(FILE)).unwrap(), br#"{"theme": "graphite","#);
    }

    #[test]
    fn valid_settings_load_and_save_without_writable_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let path = dir.join(FILE);
        let lock = path.with_extension("lock");
        fs::write(&path, r#"{"theme":"paper","serveAgents":false,"updates":false,"noPictures":["/private"]}"#).unwrap();
        fs::write(recovery_dir(&path), b"unavailable").unwrap();
        fs::create_dir(&lock).unwrap();

        let settings = load(dir, &Places::at(dir)).unwrap();
        assert_eq!(settings.theme(), "paper");
        assert_eq!(settings.serve_agents, Some(false));
        assert_eq!(settings.updates, Some(false));
        assert_eq!(settings.no_pictures, [PathBuf::from("/private")]);
        assert!(settings.recovery.is_none());

        fs::remove_dir(lock).unwrap();
        assert_eq!(write(dir, vec![(&["theme"], Some(json!("black")))]).unwrap().theme(), "black");
        let active = fs::read(&path).unwrap();
        assert_eq!(load(dir, &Places::at(dir)).unwrap().theme(), "black");
        assert!(reset_appearance(dir, &Places::at(dir)).is_err());
        assert_eq!(fs::read(&path).unwrap(), active);
    }

    #[test]
    fn a_damaged_backup_does_not_hide_the_drafts_error() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let path = dir.join(FILE);
        let recovery = recovery_dir(&path);
        fs::create_dir(&recovery).unwrap();
        fs::write(&path, r#"{"theme":"missing-draft"}"#).unwrap();
        for backup in ["{broken", r#"{"settings":{"theme":"missing-backup"},"theme":null}"#] {
            fs::write(recovery.join(LAST_GOOD), backup).unwrap();
            let settings = load(dir, &Places::at(dir)).unwrap();
            assert_eq!(settings.theme(), "graphite");
            let message = settings.recovery.unwrap();
            assert!(message.contains("no theme named missing-draft") && message.ends_with("Using defaults."));
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_oversized_linked_theme_keeps_the_last_good_theme() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let places = Places::at(dir);
        let target = dir.join("theme-source");
        fs::write(&target, r##"{"background":"#102030","corners":12}"##).unwrap();
        fs::create_dir(dir.join(themes::FOLDER)).unwrap();
        std::os::unix::fs::symlink(&target, dir.join(themes::FOLDER).join("mine.json")).unwrap();
        fs::write(dir.join(FILE), r#"{"theme":"mine"}"#).unwrap();
        let good = load(dir, &places).unwrap();

        fs::OpenOptions::new().write(true).open(target).unwrap().set_len(BYTES).unwrap();
        let recovered = load(dir, &places).unwrap();
        assert_eq!(recovered.look, good.look);
        let message = recovered.recovery.unwrap();
        assert!(message.contains("themes/mine.json: file is too large"));
    }

    #[test]
    fn settings_recovery_keeps_the_exact_accepted_theme_after_bad_edits() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let file = dir.join(FILE);
        let theme = dir.join(themes::FOLDER).join("mine.json");
        let ghostty = Places::at(dir);
        fs::create_dir(theme.parent().unwrap()).unwrap();
        fs::write(&theme, r##"{"background":"#102030","corners":12}"##).unwrap();
        fs::write(&file, r#"{"theme":"mine","footer":"full"}"#).unwrap();
        let good = load(dir, &ghostty).unwrap();
        assert_eq!(good.look.corners, 12.);
        assert_eq!(good.footer, Footer::Full);

        let broken = b"{invalid";
        fs::write(&theme, broken).unwrap();
        let from_theme_error = load(dir, &ghostty).unwrap();
        assert_eq!(from_theme_error.look, good.look);
        assert!(from_theme_error.recovery.as_deref().unwrap().contains("themes/mine.json"));

        fs::write(&file, broken).unwrap();
        let from_both_errors = load(dir, &ghostty).unwrap();
        assert_eq!(from_both_errors.look, good.look);
        assert_eq!(from_both_errors.footer, Footer::Full);
        assert_eq!(fs::read(&file).unwrap(), broken);
        assert_eq!(fs::read(&theme).unwrap(), broken);

        fs::write(&file, r#"{"theme":"paper","promptBar":"always"}"#).unwrap();
        assert!(load(dir, &ghostty).unwrap().recovery.is_none());
        fs::write(&file, broken).unwrap();
        let newer = load(dir, &ghostty).unwrap();
        assert_eq!(newer.theme(), "paper");
        assert_eq!(newer.prompt_bar, PromptBar::Always);
    }

    #[test]
    fn settings_recovery_resets_appearance_without_overwriting_drafts_or_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let file = dir.join(FILE);
        let places = Places::at(dir);
        let draft = br#"{"theme":"broken","tileBar":true,"promptAppearance":{"maxWidth":640,"corners":0},"terminal":{"fontSize":17},"serveAgents":false,"later":{"key":1}}"#;
        fs::write(&file, draft).unwrap();
        assert!(load(dir, &places).unwrap().recovery.is_some());
        let reset = reset_appearance(dir, &places).unwrap();
        assert_eq!(reset.theme(), "graphite");
        assert!(!reset.tile_bar);
        assert_eq!(reset.prompt_appearance, PromptAppearance::default());
        assert_eq!(reset.terminal.font_size, 17.);
        assert_eq!(reset.serve_agents, Some(false));
        assert_eq!(reset.file["later"], json!({"key":1}));
        assert!(load(dir, &places).unwrap().recovery.is_none());

        let broken = b"{unfinished";
        fs::write(&file, broken).unwrap();
        let reset = reset_appearance(dir, &places).unwrap();
        assert_eq!(reset.terminal.font_size, 17.);
        assert_eq!(reset.serve_agents, Some(false));
        assert_eq!(reset.file["later"], json!({"key":1}));
        reset_appearance(dir, &places).unwrap();
        let mut drafts: Vec<_> = fs::read_dir(recovery_dir(&file)).unwrap()
            .flatten().filter_map(|entry| fs::read(entry.path().join(FILE)).ok()).collect();
        drafts.sort();
        assert_eq!(drafts, [draft.to_vec(), broken.to_vec()]);
    }

    #[test]
    fn prompt_appearance_rejects_a_bad_size_without_losing_the_saved_style() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let places = Places::at(path);
        let file = path.join(FILE);
        for (width, corners) in [(320, 0), (1200, 32)] {
            fs::write(&file, json!({"promptAppearance":{"maxWidth":width,"corners":corners}}).to_string()).unwrap();
            let read = load(path, &places).unwrap();
            assert_eq!(read.prompt_appearance, PromptAppearance { max_width: width, corners: Some(corners), edge: PromptEdge::Bottom });
            assert!(read.recovery.is_none());
        }
        for (width, corners, field) in [(319, 3, "maxWidth"), (1201, 3, "maxWidth"), (600, 33, "corners")] {
            fs::write(&file, json!({"promptAppearance":{"maxWidth":width,"corners":corners}}).to_string()).unwrap();
            let read = load(path, &places).unwrap();
            assert!(read.recovery.is_some_and(|error| error.contains(field)));
            assert_eq!(read.prompt_appearance, PromptAppearance { max_width: 1200, corners: Some(32), edge: PromptEdge::Bottom });
        }
    }

    #[test]
    fn a_failed_reset_replacement_leaves_the_draft_available_at_its_original_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let draft = b"{invalid";
        fs::write(&file, draft).unwrap();
        let result = replace_preserving_draft(&file, || Err(io::Error::other("could not write defaults")));
        assert!(result.is_err());
        assert_eq!(fs::read(&file).unwrap(), draft);
    }

    #[test]
    fn every_accent_reads_as_text_and_as_a_ring_on_every_theme() {
        for (theme, colors) in THEMES {
            for accent in Accent::ALL {
                for surface in [palette::BOARD, palette::PANEL, palette::TILE, palette::FLOATING, palette::RAISED, palette::HIGHLIGHT] {
                    let ratio = palette::contrast(accent.color(theme == "paper"), colors[palette::index(surface)]);
                    assert!(ratio >= 4.5, "{theme} {accent:?}: {ratio:.2}:1");
                }
            }
        }
    }

    #[test]
    fn what_the_file_sets_wins_over_a_theme_of_any_kind() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("themes")).unwrap();
        fs::write(dir.path().join("themes/mine.json"), r##"{"background":"#000000","accent":"#00ff00","corners":2}"##).unwrap();
        let settings = |file: &str| {
            fs::write(dir.path().join(FILE), file).unwrap();
            load(dir.path(), &Places::at(dir.path()))
        };
        let color = |settings: &Settings, slot| settings.look.colors[palette::index(slot)];
        let mine = settings(r#"{"theme":"mine"}"#).unwrap();
        assert_eq!((color(&mine, palette::BOARD), color(&mine, palette::ACCENT), mine.look.corners), (0, 0x00ff00, 2.));
        for theme in ["mine", "custom", "graphite"] {
            let set = settings(&format!(r##"{{"theme":"{theme}","custom":{{"accent":"#ff0000"}},"accent":"teal","colors":{{"tile":"#123456"}}}}"##)).unwrap();
            assert_eq!((color(&set, palette::ACCENT), color(&set, palette::TILE)), (Accent::Teal.color(false), 0x123456), "{theme}");
        }
        let accepted = settings(r##"{"theme":"custom","custom":{"background":"#fafafa"}}"##).unwrap();
        assert_eq!(color(&accepted, palette::BOARD), 0xfafafa);
        for (draft, problem) in [
            (r#"{"theme":"gone"}"#, "no theme named gone"),
            (r#"{"custom":{"contrast":200}}"#, "custom.contrast"),
        ] {
            let recovered = settings(draft).unwrap();
            assert_eq!(recovered.look, accepted.look);
            assert!(recovered.recovery.as_deref().unwrap().contains(problem));
        }
    }

    #[test]
    fn a_terminal_stands_on_a_custom_theme_and_keeps_the_colors_that_ghostty_numbers() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("config"), "palette = 1=#ff0000\npalette = 2=#00ff00\nbackground = #101010\nforeground = #eeeeee\n").unwrap();
        let settings = |file: &str| {
            fs::write(dir.path().join(FILE), file).unwrap();
            load(dir.path(), &Places::at(dir.path())).unwrap().terminal_colors
        };
        let custom = settings(r##"{"theme":"custom","custom":{"colors":{"ansiRed":"#aa0000"}}}"##);
        let numbered = |n| custom.color(vt100::Color::Idx(n), 0);
        assert_eq!((custom.ink, custom.paper, numbered(1), numbered(2)), (INK, TILE, palette::ANSI[1], 0x00ff00));
        assert_eq!(settings(r##"{"theme":"custom","terminal":{"background":"#222222"}}"##).paper, 0x222222);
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
            assert!(parse(text.as_bytes(), Arc::default(), Arc::default).unwrap_err().contains(named), "{text}");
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
        assert_eq!((*font_size, *cursor, *copy_on_select, *clipboard_write), (14., Cursor::Bar, true, false));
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

    #[test]
    fn a_direct_write_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        fs::write(&file, b"{}").unwrap();
        smol::block_on(async {
            let (_watcher, changes) = watch(dir.path().to_owned(), WatchFiles::Settings).await.unwrap();
            fs::write(file, br#"{"theme":"black"}"#).unwrap();
            assert!(observed(&changes).await, "in-place save was not observed");
        });
    }
}
