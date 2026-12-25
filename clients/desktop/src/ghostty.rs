//! What a person has set in Ghostty that a board's terminals take where `settings.json` says
//! nothing: fonts, colors, the cursor, the clipboard, and the keys that type a text of their own.
//!
//! Ghostty's files are only read, and as Ghostty reads them: a file, then those that it includes,
//! over the theme that they name. Its font size stays its own, as the sizes of tiles count on the
//! app's, and so do its windows, their padding and what shows through them.

use crate::{settings::Cursor, terminal};
use gpui::{Keystroke, Modifiers, SharedString};
use std::{
    collections::{HashSet, VecDeque},
    env, fs,
    path::{Path, PathBuf},
};

const BYTES: u64 = 1 << 20;
const FILES: usize = 64;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Ghostty {
    /// The font, and then those for what it lacks.
    pub(crate) fonts: Vec<SharedString>,
    /// Colors by their numbers, of which the last one counts.
    pub(crate) palette: Vec<(u8, u32)>,
    pub(crate) foreground: Option<u32>,
    pub(crate) background: Option<u32>,
    pub(crate) cursor_color: Option<u32>,
    pub(crate) selection_background: Option<u32>,
    pub(crate) selection_foreground: Option<u32>,
    pub(crate) cursor: Option<Cursor>,
    pub(crate) copy_on_select: Option<bool>,
    pub(crate) clipboard_write: Option<bool>,
    keys: Vec<(Chord, Vec<u8>)>,
}

/// A key as GPUI names it, without the Shift of a symbol, and what is held with it.
#[derive(Clone, Debug, PartialEq)]
struct Chord {
    modifiers: Modifiers,
    key: String,
}

/// Where Ghostty has its files.
pub(crate) struct Places {
    configs: Vec<PathBuf>,
    themes: Vec<PathBuf>,
    home: PathBuf,
}

impl Places {
    /// This user's.
    pub(crate) fn here() -> Self {
        let dir = |name: &str| env::var_os(name).filter(|dir| !dir.is_empty()).map(PathBuf::from);
        let home = dir("HOME").unwrap_or_default();
        let own = dir("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")).join("ghostty");
        let mut themes = vec![own.join("themes")];
        themes.extend(dir("GHOSTTY_RESOURCES_DIR").map(|dir| dir.join("themes")));
        let mut configs = vec![own];
        if cfg!(target_os = "macos") {
            configs.push(home.join("Library/Application Support/com.mitchellh.ghostty"));
            let app = "Applications/Ghostty.app/Contents/Resources/ghostty/themes";
            themes.extend([Path::new("/").join(app), home.join(app)]);
        }
        let shared = env::var_os("XDG_DATA_DIRS").filter(|dirs| !dirs.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        themes.extend(env::split_paths(&shared).map(|dir| dir.join("ghostty/themes")));
        let configs = configs.iter().flat_map(|dir| [dir.join("config"), dir.join("config.ghostty")]).collect();
        Self { configs, themes, home }
    }

    #[cfg(test)]
    pub(crate) fn at(dir: &Path) -> Self {
        Self { configs: vec![dir.join("config")], themes: vec![dir.join("themes")], home: dir.into() }
    }

    fn theme(&self, name: &str) -> Option<String> {
        if Path::new(name).is_absolute() {
            return read_text(Path::new(name));
        }
        if name.is_empty() || name.contains(['/', '\\']) {
            return None;
        }
        self.themes.iter().find_map(|dir| read_text(&dir.join(name)))
    }
}

/// Reads Ghostty's settings, blocking: for a dark theme of the app, and for a light one.
pub(crate) fn read(places: &Places) -> [Ghostty; 2] {
    let mut set = Vec::new();
    let mut theme = String::new();
    let mut loaded = HashSet::new();
    let mut files: VecDeque<_> = places.configs.iter().cloned().collect();
    while let Some(file) = files.pop_front() {
        if loaded.len() == FILES || !loaded.insert(file.clone()) {
            continue;
        }
        let Some(text) = read_text(&file) else { continue };
        for (key, value) in lines(&text) {
            match key {
                "config-file" => {
                    // A `?` marks a file that need not be there. None of them does here.
                    let name = unquoted(value.strip_prefix('?').unwrap_or(value));
                    let name = name.strip_prefix('?').unwrap_or(name);
                    let dir = file.parent().unwrap_or(&places.home);
                    if !name.is_empty() {
                        files.push_back(name.strip_prefix("~/").map_or_else(|| dir.join(name), |name| places.home.join(name)));
                    }
                }
                "theme" => theme = value.into(),
                _ => set.push((key.to_owned(), value.to_owned())),
            }
        }
    }
    let [dark, light] = themes(&theme);
    let read = |theme: &str| {
        let mut ghostty = Ghostty::default();
        let theme = places.theme(theme).unwrap_or_default();
        for (key, value) in lines(&theme).chain(set.iter().map(|(key, value)| (&**key, &**value))) {
            ghostty.set(key, value);
        }
        ghostty
    };
    let of_dark = read(dark);
    let of_light = if light == dark { of_dark.clone() } else { read(light) };
    [of_dark, of_light]
}

fn read_text(file: &Path) -> Option<String> {
    fs::metadata(file).ok().filter(|meta| meta.is_file() && meta.len() <= BYTES)?;
    fs::read_to_string(file).ok()
}

/// The `key = value` lines of a file.
fn lines(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().map(str::trim).filter(|line| !line.starts_with('#')).filter_map(|line| {
        let (key, value) = line.split_once('=')?;
        Some((key.trim_end(), unquoted(value.trim_start())))
    })
}

fn unquoted(value: &str) -> &str {
    value.strip_prefix('"').and_then(|value| value.strip_suffix('"')).unwrap_or(value)
}

/// The dark and the light theme that `value` names: `Name` for both, or `light:A,dark:B`.
fn themes(value: &str) -> [&str; 2] {
    let of = |scheme: &str| value.split(',').find_map(|part| part.trim().strip_prefix(scheme)).map(str::trim);
    match (of("dark:"), of("light:")) {
        (None, None) => [value; 2],
        (dark, light) => [dark.or(light).unwrap_or_default(), light.or(dark).unwrap_or_default()],
    }
}

/// `#rrggbb` or `#rgb`, also without the `#`.
fn color(text: &str) -> Option<u32> {
    let digits = text.strip_prefix('#').unwrap_or(text);
    if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let number = u32::from_str_radix(digits, 16).ok()?;
    match digits.len() {
        6 => Some(number),
        3 => Some(((number & 0xf00) * 0x1100) | ((number & 0xf0) * 0x110) | ((number & 0xf) * 0x11)),
        _ => None,
    }
}

impl Ghostty {
    /// Takes one line. An empty value goes back to Ghostty's own, and one it cannot read says nothing.
    fn set(&mut self, key: &str, value: &str) {
        fn change<T>(now: &mut Option<T>, value: &str, read: impl FnOnce(&str) -> Option<T>) {
            if value.is_empty() {
                *now = None;
            } else if let Some(read) = read(value) {
                *now = Some(read);
            }
        }
        match key {
            "font-family" if value.is_empty() => self.fonts.clear(),
            "font-family" => self.fonts.push(value.to_owned().into()),
            "palette" => {
                let read = value.split_once('=').and_then(|(n, value)| {
                    let n = n.trim();
                    let n = n.strip_prefix("0x").map_or_else(|| n.parse().ok(), |n| u8::from_str_radix(n, 16).ok());
                    Some((n?, color(value.trim())?))
                });
                self.palette.extend(read);
            }
            "foreground" => change(&mut self.foreground, value, color),
            "background" => change(&mut self.background, value, color),
            "cursor-color" => change(&mut self.cursor_color, value, color),
            "selection-background" => change(&mut self.selection_background, value, color),
            "selection-foreground" => change(&mut self.selection_foreground, value, color),
            "cursor-style" => change(&mut self.cursor, value, |value| match value {
                "block" | "block_hollow" => Some(Cursor::Block),
                "bar" => Some(Cursor::Bar),
                "underline" => Some(Cursor::Underline),
                _ => None,
            }),
            // `true` is the primary selection, which has a selection anyway.
            "copy-on-select" => change(&mut self.copy_on_select, value, |value| Some(value == "clipboard")),
            // There is nothing here to ask with.
            "clipboard-write" => change(&mut self.clipboard_write, value, |value| Some(value == "allow")),
            "keybind" => self.bind(value),
            _ => {}
        }
    }

    fn bind(&mut self, value: &str) {
        if value == "clear" {
            return self.keys.clear();
        }
        // The first `=` that is not a key itself, as in `super+==text:x`.
        let at = value.match_indices('=').map(|(at, _)| at)
            .find(|&at| at > 0 && !matches!(value.as_bytes()[at - 1], b'+' | b'>' | b':'));
        let Some(at) = at else { return };
        let (trigger, action) = (value[..at].trim(), value[at + 1..].trim_start());
        let Some(chord) = Chord::parse(trigger) else { return };
        // Whatever else it does now, it no longer types.
        self.keys.retain(|(bound, _)| *bound != chord);
        let text = if let Some(text) = action.strip_prefix("text:") {
            unescaped(text)
        } else {
            action.strip_prefix("csi:").map(|text| format!("\x1b[{text}").into_bytes())
                .or_else(|| action.strip_prefix("esc:").map(|text| format!("\x1b{text}").into_bytes()))
        };
        self.keys.extend(text.map(|text| (chord, text)));
    }

    /// What `key` types instead of its own text, if it is bound to something. `shift` says whether
    /// Shift is down, which GPUI leaves out of a symbol's key.
    pub(crate) fn typed(&self, key: &Keystroke, shift: bool) -> Option<&[u8]> {
        if self.keys.is_empty() {
            return None;
        }
        let mut buffer = [0; 4];
        let mut chars = key.key.chars();
        let name = match (chars.next(), chars.next()) {
            (Some(ch), None) => terminal::unshifted(ch, shift).encode_utf8(&mut buffer),
            _ => key.key.as_str(),
        };
        let modifiers = Modifiers { shift, function: false, ..key.modifiers };
        self.keys.iter().find(|(chord, _)| chord.modifiers == modifiers && chord.key == name).map(|(_, text)| &**text)
    }
}

impl Chord {
    /// A trigger such as `ctrl+shift+enter`. None for a sequence of keys, or a key of no name.
    fn parse(trigger: &str) -> Option<Self> {
        let mut rest = trigger;
        while let Some(more) = ["global:", "all:", "unconsumed:", "performable:"].iter().find_map(|one| rest.strip_prefix(one)) {
            rest = more;
        }
        if rest.contains('>') && rest != ">" {
            return None;
        }
        let (held, key) = match rest.strip_suffix('+') {
            Some(held) => (held.strip_suffix('+').unwrap_or(held), "+"),
            None => rest.rsplit_once('+').unwrap_or(("", rest)),
        };
        let mut modifiers = Modifiers::default();
        for name in held.split('+').filter(|name| !name.is_empty()) {
            match name.to_ascii_lowercase().as_str() {
                "super" | "cmd" | "command" => modifiers.platform = true,
                "shift" => modifiers.shift = true,
                "alt" | "opt" | "option" => modifiers.alt = true,
                "ctrl" | "control" => modifiers.control = true,
                _ => return None,
            }
        }
        let key = key.to_lowercase();
        let key = match key.as_str() {
            "" => return None,
            "return" => "enter",
            "esc" => "escape",
            " " => "space",
            "equal" => "=",
            "minus" => "-",
            "plus" => "+",
            "comma" => ",",
            "period" => ".",
            "slash" => "/",
            "backslash" => "\\",
            "semicolon" => ";",
            "quote" | "apostrophe" => "'",
            "backquote" | "grave" | "grave_accent" => "`",
            "bracket_left" | "left_bracket" => "[",
            "bracket_right" | "right_bracket" => "]",
            "page_up" => "pageup",
            "page_down" => "pagedown",
            key => ["arrow_", "key_", "digit_"].iter().find_map(|prefix| key.strip_prefix(prefix)).unwrap_or(key),
        };
        Some(Self { modifiers, key: key.into() })
    }
}

/// The bytes of a text with the escapes of a Zig string. None if one of them is broken.
fn unescaped(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((plain, escape)) = rest.split_once('\\') {
        bytes.extend(plain.bytes());
        let kind = escape.chars().next()?;
        rest = &escape[kind.len_utf8()..];
        match kind {
            'n' => bytes.push(b'\n'),
            'r' => bytes.push(b'\r'),
            't' => bytes.push(b'\t'),
            '\\' | '\'' | '"' => bytes.push(kind as u8),
            'x' => {
                bytes.push(u8::from_str_radix(rest.get(..2)?, 16).ok()?);
                rest = &rest[2..];
            }
            'u' => {
                let (code, after) = rest.strip_prefix('{')?.split_once('}')?;
                let ch = char::from_u32(u32::from_str_radix(code, 16).ok()?)?;
                bytes.extend(ch.encode_utf8(&mut [0; 4]).bytes());
                rest = after;
            }
            _ => return None,
        }
    }
    bytes.extend(rest.bytes());
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_files(files: &[(&str, &str)]) -> [Ghostty; 2] {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("themes")).unwrap();
        for (name, text) in files {
            fs::write(dir.path().join(name), text).unwrap();
        }
        read(&Places::at(dir.path()))
    }

    fn config(text: &str) -> Ghostty {
        let [dark, _] = read_files(&[("config", text)]);
        dark
    }

    #[test]
    fn a_config_goes_over_its_theme_and_the_files_that_it_includes_go_over_it() {
        let [dark, light] = read_files(&[
            ("config", concat!(
                "# mine\n font-family = \"Some Mono\" \nfont-family=Some Icons\nfont-size = 24\n",
                "theme = Night\nforeground = #123\nconfig-file = \"more\"\nconfig-file = ?absent\nconfig-file = ~/last\n",
                "palette = 2=#00ff00\nbackground-opacity = 0.8\ncursor-style = bar\ncopy-on-select = clipboard\n",
            )),
            ("more", "cursor-style = underline\npalette = 0x3=00ffff\nconfig-file = config\ncursor-color = nonsense\n"),
            ("last", "clipboard-write = ask\n"),
            ("themes/Night", concat!(
                "palette = 1=#ff0000\npalette = 2=#111111\nbackground = #121212\nforeground = #a0a0a0\n",
                "cursor-color = #bbbbbb\nselection-background = #453b39\nselection-foreground = #b6bbc0\n",
            )),
        ]);
        assert_eq!(dark, light);
        assert_eq!(dark.fonts, ["Some Mono", "Some Icons"]);
        assert_eq!(dark.palette, [(1, 0xff0000), (2, 0x111111), (2, 0x00ff00), (3, 0x00ffff)]);
        assert_eq!((dark.foreground, dark.background), (Some(0x112233), Some(0x121212)));
        assert_eq!((dark.cursor_color, dark.cursor), (Some(0xbbbbbb), Some(Cursor::Underline)));
        assert_eq!((dark.selection_background, dark.selection_foreground), (Some(0x453b39), Some(0xb6bbc0)));
        assert_eq!((dark.copy_on_select, dark.clipboard_write), (Some(true), Some(false)));
    }

    #[test]
    fn a_theme_may_differ_for_light_and_dark_and_may_be_missing() {
        let files = |theme| read_files(&[
            ("config", theme), ("themes/A b", "background = ffffff\n"), ("themes/B", "background = 000000\n"),
            ("secret", "background = 777777\n"),
        ]).map(|ghostty| ghostty.background);
        assert_eq!(files("theme = light:A b,dark:B"), [Some(0), Some(0xffffff)]);
        assert_eq!(files("theme = \"dark:B, light:A b\""), [Some(0), Some(0xffffff)]);
        assert_eq!(files("theme = light:A b"), [Some(0xffffff); 2]);
        assert_eq!(files("theme = B\nbackground ="), [None; 2]);
        for none in ["theme = Gone", "theme = ../secret", "theme ="] {
            assert_eq!(files(none), [None; 2], "{none}");
        }
    }

    #[test]
    fn keys_that_type_a_text_type_it_until_they_are_bound_to_something_else() {
        let typed = |config: &Ghostty, chord: &'static str| {
            let mut key = Keystroke::parse(chord).unwrap();
            let shift = std::mem::take(&mut key.modifiers.shift);
            key.modifiers.shift = shift && key.key.len() > 1;
            config.typed(&key, shift).map(<[u8]>::to_vec)
        };
        let keys = config(concat!(
            "keybind = shift+enter=text:\\n\nkeybind = alt+backspace=text:\\x1b\\x7f\n",
            "keybind = ctrl+left_bracket=text:a=b\\u{e9}\\\\\nkeybind = super+==csi:17~\nkeybind = ctrl+shift+slash=esc:d\n",
            "keybind = \"alt+arrow_up=text:up\"\nkeybind = ctrl+a>n=text:no\nkeybind = ctrl+t=new_tab\n",
            "keybind = ctrl+k=text:\\q\nkeybind = ctrl+j=text:j\nkeybind = ctrl+j=unbind\n",
        ));
        for (chord, text) in [
            ("shift-enter", "\n"), ("alt-backspace", "\x1b\x7f"), ("ctrl-[", "a=bé\\"), ("cmd-=", "\x1b[17~"),
            ("ctrl-shift-?", "\x1bd"), ("alt-up", "up"),
        ] {
            assert_eq!(typed(&keys, chord).as_deref(), Some(text.as_bytes()), "{chord}");
        }
        for chord in ["enter", "ctrl-shift-enter", "backspace", "ctrl-n", "ctrl-t", "ctrl-k", "ctrl-j"] {
            assert_eq!(typed(&keys, chord), None, "{chord}");
        }
        assert_eq!(typed(&config("keybind = ctrl+j=text:j\nkeybind = clear"), "ctrl-j"), None);
    }
}
