//! The viewer's colors: a theme's surfaces, lines, ink and accents, and the Mac palette for artwork.
//!
//! A color is a `u32`: 24 bits of RGB, or one of the theme's slots below, which [`rgb`] looks up as
//! it draws. The rest of the viewer names slots, so a new theme reaches all of it at its next frame.

use easl_desktop::DrawingColor;
use gpui::Rgba;
use std::{fmt::Write as _, sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed}};

/// Marks a theme slot, above the 24 bits of a literal color.
const SLOT: u32 = 1 << 24;

macro_rules! slots {
    ($($(#[$doc:meta])* $name:ident = $key:literal, $graphite:literal, $black:literal, $paper:literal;)+) => {
        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        enum Index { $($name),+ }
        $($(#[$doc])* pub(crate) const $name: u32 = SLOT | Index::$name as u32;)+
        /// Every slot, by the name that the settings file's `colors` give it.
        pub(crate) const SLOTS: &[(&str, u32)] = &[$(($key, $name)),+];
        const GRAPHITE: [u32; SLOTS.len()] = [$($graphite),+];
        const BLACK: [u32; SLOTS.len()] = [$($black),+];
        const PAPER: [u32; SLOTS.len()] = [$($paper),+];
        static CURRENT: [AtomicU32; SLOTS.len()] = [$(AtomicU32::new($graphite)),+];
    };
}

slots! {
    // Surfaces. In a dark theme each one sits a step above the one it is drawn on.
    /// The canvas behind everything on the board.
    BOARD = "board", 0x080808, 0x000000, 0xececec;
    GRID_DOT = "gridDot", 0x272727, 0x202020, 0xc8c8c8;
    /// Groups, the work panel, the footer, the wells that hold text, and the interior of a semi-filled
    /// shape.
    PANEL = "panel", 0x0f0f0f, 0x0a0a0a, 0xf5f5f5;
    /// Tiles, rows that wait for the user, notices on the canvas, a solid shape's interior, and an
    /// arrow's caption chip.
    TILE = "tile", 0x171717, 0x111111, 0xffffff;
    /// The title bar of a tile, one quiet step from its body.
    HEADER = "header", 0x1d1d1d, 0x181818, 0xf7f7f7;
    /// What floats over the board: menus, dialogs, the toolbar, the Prompt.
    FLOATING = "floating", 0x1e1e1e, 0x191919, 0xffffff;
    /// Controls at rest on a tile or a floating surface: buttons, an ask's options, and chips.
    RAISED = "raised", 0x262626, 0x212121, 0xefefef;
    /// What is under the pointer or the keyboard's cursor, and the choice that is on.
    HIGHLIGHT = "highlight", 0x303030, 0x2b2b2b, 0xe3e3e3;

    // Lines.
    /// The 1 px edge of a group, a titled tile, a notice, the work panel, the footer, or what floats. It only sharpens an
    /// edge that a surface step or text already marks, so it stays as quiet as a macOS separator.
    HAIRLINE = "hairline", 0x323232, 0x2d2d2d, 0xd4d4d4;
    /// Default drawing outlines, and the edge of an untitled tile.
    OUTLINE = "outline", 0x737373, 0x737373, 0x767676;
    /// The ring around the highlighted drawer row and the field that has the keys, and its caret.
    FOCUS_RING = "focusRing", 0x8a8a8a, 0x8a8a8a, 0x6a6a6a;

    // Ink.
    /// Titles, questions, labels, and the footer's status.
    INK = "ink", 0xededed, 0xf2f2f2, 0x171717;
    /// Previews, askers, reasons, expiry, inert context, and key hints.
    MUTED = "muted", 0x9d9d9d, 0x9d9d9d, 0x595959;

    // Accents.
    /// Selection, the recommended option, context that leads to a tile, and the Needs-you count.
    ACCENT = "accent", 0x5c9dff, 0x5c9dff, 0x0b57c2;
    REVEAL = "reveal", 0xbf5af2, 0xbf5af2, 0x9a2fd0;
    /// Behind selected text in a field: the selection's accent, dimmed for its ink to read on it.
    SELECTED_TEXT = "selectedText", 0x26436e, 0x203a62, 0xb9d3fb;
    /// What no longer matches the host: a view that no longer follows it, and an answer or a note
    /// composed for what it has since changed. Also an agent that waits for its person.
    STALE = "warning", 0xffb02e, 0xffb02e, 0x8a5000;
    /// A board that could not be read, on its notice's title and edge, and an answer or a note save
    /// that failed.
    ERROR = "error", 0xff665c, 0xff665c, 0xb3261e;
    /// Behind the notice for a board that could not be read.
    ERROR_SURFACE = "errorSurface", 0x2a1212, 0x250e0e, 0xfbe4e2;
    /// Finished work.
    DONE = "done", 0x3ecf6b, 0x3ecf6b, 0x1c6e2e;
    /// An open question.
    ASK = "ask", 0x3cbcf5, 0x3cbcf5, 0x0a5f7d;
    /// A tile that someone marked for attention.
    MARKED = "marked", 0xff5fa2, 0xff5fa2, 0xa12463;

    // Diffs.
    ADDED_SURFACE = "addedSurface", 0x15301f, 0x0f2618, 0xd9f2e2;
    ADDED_MARK = "added", 0x4fce80, 0x4fce80, 0x1a6b3a;
    REMOVED_SURFACE = "removedSurface", 0x361c1e, 0x2c1416, 0xfadfe0;
    REMOVED_MARK = "removed", 0xff7f7a, 0xff7f7a, 0xa3262c;

    // Code.
    COMMENT = "comment", 0x8f8f8f, 0x8f8f8f, 0x636363;
    STRING = "string", 0x8ecb6b, 0x8ecb6b, 0x2f6b1d;
    NUMBER = "number", 0xf2a44c, 0xf2a44c, 0x8a4b00;
    KEYWORD = "keyword", 0xb48eff, 0xb48eff, 0x6a35b8;
    NAME = "name", 0x5cb8f0, 0x5cb8f0, 0x12608a;
    FOUND = "found", 0x5c4324, 0x5c4324, 0xffe08a;
    FOUND_CURRENT = "foundCurrent", 0x294d75, 0x294d75, 0xa9cdfb;

    // The 16 colors that a terminal's programs name by number, unless `terminal.colors` sets them.
    // On paper the two whites are grays, as programs take them for text on their own background.
    ANSI_BLACK = "ansiBlack", 0x1b1b1b, 0x1b1b1b, 0x171717;
    ANSI_RED = "ansiRed", 0xe5534b, 0xe5534b, 0xb3261e;
    ANSI_GREEN = "ansiGreen", 0x43b05c, 0x43b05c, 0x1c6e2e;
    ANSI_YELLOW = "ansiYellow", 0xe5c07b, 0xe5c07b, 0x7a5200;
    ANSI_BLUE = "ansiBlue", 0x538ae6, 0x538ae6, 0x0b57c2;
    ANSI_MAGENTA = "ansiMagenta", 0xb472df, 0xb472df, 0x8f2fb8;
    ANSI_CYAN = "ansiCyan", 0x49b7c5, 0x49b7c5, 0x0a5f7d;
    ANSI_WHITE = "ansiWhite", 0xe0e0e0, 0xe0e0e0, 0x5c5c5c;
    ANSI_BRIGHT_BLACK = "ansiBrightBlack", 0x7c7c7c, 0x7c7c7c, 0x6e6e6e;
    ANSI_BRIGHT_RED = "ansiBrightRed", 0xff7a72, 0xff7a72, 0xc9302a;
    ANSI_BRIGHT_GREEN = "ansiBrightGreen", 0x62d173, 0x62d173, 0x23803a;
    ANSI_BRIGHT_YELLOW = "ansiBrightYellow", 0xf3df89, 0xf3df89, 0x8f6100;
    ANSI_BRIGHT_BLUE = "ansiBrightBlue", 0x79a9ff, 0x79a9ff, 0x1f6fe0;
    ANSI_BRIGHT_MAGENTA = "ansiBrightMagenta", 0xd993ff, 0xd993ff, 0xa43fd0;
    ANSI_BRIGHT_CYAN = "ansiBrightCyan", 0x65ddeb, 0x65ddeb, 0x0f7392;
    ANSI_BRIGHT_WHITE = "ansiBrightWhite", 0xffffff, 0xffffff, 0x757575;
}

/// The slots of a terminal's 16 colors, in their order.
pub(crate) const ANSI: [u32; 16] = [
    ANSI_BLACK, ANSI_RED, ANSI_GREEN, ANSI_YELLOW, ANSI_BLUE, ANSI_MAGENTA, ANSI_CYAN, ANSI_WHITE,
    ANSI_BRIGHT_BLACK, ANSI_BRIGHT_RED, ANSI_BRIGHT_GREEN, ANSI_BRIGHT_YELLOW, ANSI_BRIGHT_BLUE,
    ANSI_BRIGHT_MAGENTA, ANSI_BRIGHT_CYAN, ANSI_BRIGHT_WHITE,
];

/// A named set of colors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Theme {
    /// Neutral grays on near-black.
    #[default]
    Graphite,
    /// The same on true black, for an OLED display.
    Black,
    /// Dark ink on light grays.
    Paper,
}

impl Theme {
    pub(crate) const ALL: [Self; 3] = [Self::Graphite, Self::Black, Self::Paper];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Graphite => "Graphite",
            Self::Black => "Black",
            Self::Paper => "Paper",
        }
    }

    const fn colors(self) -> &'static [u32; SLOTS.len()] {
        match self {
            Self::Graphite => &GRAPHITE,
            Self::Black => &BLACK,
            Self::Paper => &PAPER,
        }
    }

    /// The theme's own color for `slot`, whichever theme is current.
    pub(crate) const fn color(self, slot: u32) -> u32 {
        self.colors()[(slot & 0xff) as usize]
    }
}

/// Counts the changes of what web pages take from the app: its colors and fonts.
static LOOK: AtomicU64 = AtomicU64::new(0);

/// Which look is current. Another one means that a page was drawn in the one before.
pub(crate) fn look() -> u64 {
    LOOK.load(Relaxed)
}

pub(crate) fn new_look() {
    LOOK.fetch_add(1, Relaxed);
}

/// The theme for the pages of HTML tiles, as the HTML kit's variables. `ui` and `mono` are fonts.
pub(crate) fn kit(ui: &str, mono: &str) -> String {
    let (card, muted, on_accent) = if light() { (PANEL, RAISED, 0xffffff) } else { (RAISED, HIGHLIGHT, 0x101010) };
    let mut css = String::from(":root{");
    for (name, color) in [
        ("background", TILE), ("foreground", INK), ("muted", muted), ("muted-foreground", MUTED), ("border", HAIRLINE),
        ("card", card), ("accent", ACCENT), ("accent-foreground", on_accent), ("code", PANEL), ("warn", STALE), ("ok", DONE),
    ] {
        let _ = write!(css, "--canvas-{name}:#{:06x};", resolve(color));
    }
    for (name, font, rest) in [("font", ui, "Inter,system-ui,sans-serif"), ("mono", mono, "ui-monospace,monospace")] {
        // A font's name comes from a file, and must not end the string or the style.
        let font: String = font.chars().filter(|c| c.is_alphanumeric() || " -_".contains(*c)).collect();
        let _ = write!(css, "--canvas-{name}:\"{font}\",{rest};");
    }
    css.push('}');
    css
}

/// Shows `theme` with the literal colors in `changed` in place of its own, by slot. Returns whether
/// any color changed.
pub(crate) fn show(theme: Theme, changed: impl IntoIterator<Item = (u32, u32)>) -> bool {
    let mut colors = *theme.colors();
    for (slot, color) in changed {
        colors[(slot & 0xff) as usize] = color & 0xffffff;
    }
    let mut new = false;
    for (current, color) in CURRENT.iter().zip(colors) {
        new |= current.swap(color, Relaxed) != color;
    }
    if new {
        new_look();
    }
    new
}

/// The RGB of a literal color, or of a theme slot now.
pub(crate) fn resolve(color: u32) -> u32 {
    if color & SLOT == 0 { color } else { CURRENT[(color & 0xff) as usize].load(Relaxed) }
}

/// Whether the theme now has dark ink on light tiles.
pub(crate) fn light() -> bool {
    resolve(TILE) & 0xff00 > 0x8000
}

pub(crate) fn rgb(color: u32) -> Rgba {
    gpui::rgb(resolve(color))
}

/// `color` at `alpha` of 255.
pub(crate) fn tint(color: u32, alpha: u8) -> Rgba {
    gpui::rgba((resolve(color) << 8) | u32::from(alpha))
}

pub(crate) const fn drawing_color(color: DrawingColor) -> u32 {
    match color {
        DrawingColor::Default => OUTLINE,
        DrawingColor::Grey => 0x98989d,
        DrawingColor::Blue => 0x0a84ff,
        DrawingColor::Green => 0x32d74b,
        DrawingColor::Orange => 0xff9f0a,
        DrawingColor::Red => 0xff453a,
        DrawingColor::Violet => 0xbf5af2,
        DrawingColor::Hex(rgb) => rgb & 0xffffff,
    }
}

#[cfg(test)]
fn channels(color: u32) -> [u8; 3] {
    [(color >> 16) as u8, (color >> 8) as u8, color as u8]
}

/// WCAG 2 relative luminance of an sRGB color, or of a theme slot now.
#[cfg(test)]
fn luminance(color: u32) -> f64 {
    let color = resolve(color);
    let [r, g, b] = channels(color).map(|channel| {
        let c = f64::from(channel) / 255.;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// WCAG 2 contrast ratio, from 1 to 21.
#[cfg(test)]
pub(crate) fn contrast(a: u32, b: u32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_font_name_cannot_leave_its_place_in_a_page() {
        let css = kit("A\"}</style><script>x</script>", "Fira Code");
        assert!(css.starts_with(":root{") && css.ends_with('}') && !css.contains('<'), "{css}");
        assert!(css.contains("--canvas-font:\"Astylescriptxscript\","), "{css}");
        assert!(css.contains("--canvas-mono:\"Fira Code\","), "{css}");
    }

    /// The colors that `theme` gives a literal color or a slot.
    fn of(theme: Theme, color: u32) -> u32 {
        if color & SLOT == 0 { color } else { theme.color(color) }
    }

    fn name(color: u32) -> &'static str {
        SLOTS.iter().find(|(_, slot)| *slot == color).unwrap().0
    }

    fn check(minimum: f64, pairs: impl IntoIterator<Item = (u32, u32)>) {
        for (ink, surface) in pairs {
            for theme in Theme::ALL {
                let ratio = contrast(of(theme, ink), of(theme, surface));
                assert!(ratio >= minimum, "{theme:?}: {} on {} is {ratio:.2}:1, under {minimum}:1", name(ink), name(surface));
            }
        }
    }

    #[test]
    fn neutral_surfaces_lines_and_ink_have_no_tint() {
        for color in [BOARD, GRID_DOT, PANEL, TILE, HEADER, FLOATING, RAISED, HIGHLIGHT, HAIRLINE, OUTLINE, FOCUS_RING, INK, MUTED] {
            for theme in Theme::ALL {
                let [r, g, b] = channels(of(theme, color));
                assert!(r == g && g == b, "{theme:?}: {} is tinted", name(color));
            }
        }
    }

    #[test]
    fn dark_surfaces_step_up_from_the_board() {
        for theme in [Theme::Graphite, Theme::Black] {
            let stack = [BOARD, PANEL, TILE, HEADER, FLOATING, RAISED, HIGHLIGHT, HAIRLINE].map(|slot| luminance(of(theme, slot)));
            assert!(stack.windows(2).all(|pair| pair[0] < pair[1]), "{theme:?}");
        }
    }

    #[test]
    fn text_meets_wcag_aa_on_every_surface_it_sits_on() {
        let surfaces = [BOARD, PANEL, TILE, HEADER, FLOATING, RAISED, HIGHLIGHT, ERROR_SURFACE];
        check(4.5, surfaces.into_iter().flat_map(|surface| [INK, MUTED, ACCENT].map(|ink| (ink, surface))));
        // A row's notice, failure and state sit on the panel, the row, and the highlighted row.
        check(4.5, [PANEL, TILE, FLOATING, HIGHLIGHT].into_iter().flat_map(|surface| [STALE, ERROR].map(|ink| (ink, surface))));
        check(4.5, [(ERROR, ERROR_SURFACE), (INK, SELECTED_TEXT)]);
        check(4.5, [TILE].into_iter().flat_map(|surface| [COMMENT, STRING, NUMBER, KEYWORD, NAME].map(|ink| (ink, surface))));
        // A program's own text on its tile, but for black, which is for backgrounds.
        check(4., ANSI[1..].iter().map(|&ink| (ink, TILE)));
        check(4.5, [(INK, ADDED_SURFACE), (ADDED_MARK, ADDED_SURFACE), (INK, REMOVED_SURFACE), (REMOVED_MARK, REMOVED_SURFACE), (INK, FOUND), (INK, FOUND_CURRENT)]);
    }

    #[test]
    fn rings_outlines_and_frames_meet_wcag_non_text_contrast() {
        // Selection rings and outlines on the canvas, where shapes and arrows cross every surface.
        check(3., [BOARD, PANEL, TILE, RAISED].into_iter().flat_map(|surface| [(ACCENT, surface), (OUTLINE, surface)]));
        // The dots that say how a tile is doing, on its header and on the canvas.
        check(3., [BOARD, PANEL, HEADER, RAISED].into_iter().flat_map(|surface| [DONE, ASK, MARKED, STALE].map(|dot| (dot, surface))));
        // Rings in the drawer, and a field's caret.
        check(3., [(ACCENT, HIGHLIGHT), (FOCUS_RING, HIGHLIGHT), (FOCUS_RING, TILE), (FOCUS_RING, PANEL), (ERROR, BOARD)]);
    }

    #[test]
    fn a_literal_color_draws_as_itself_and_a_slot_as_the_themes() {
        assert_eq!(resolve(0x0a84ff), 0x0a84ff);
        assert_eq!(resolve(drawing_color(DrawingColor::Default)), Theme::Graphite.color(OUTLINE));
        assert_eq!(tint(0x0a84ff, 0x24), gpui::rgba(0x0a84ff24));
    }
}
