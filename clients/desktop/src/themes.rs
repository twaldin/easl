//! Themes made from a few seeds: a background, an accent, a contrast, and how round corners are.
//! Every other color follows from them by the steps that Graphite takes, or Paper on a light
//! background, in OKLCH, where a hue keeps its look as its lightness changes. What is text is then
//! moved until it reads at 4.5:1.

use crate::palette::{self, Colors, GRAPHITE, index, luminance};
use gpui::SharedString;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};

/// The themes that come with the app as files, besides those of [`palette`].
const BUNDLED: [(&str, &str); 3] = [
    ("hardcore", include_str!("../assets/themes/hardcore.json")),
    ("ink", include_str!("../assets/themes/ink.json")),
    ("ember", include_str!("../assets/themes/ember.json")),
];
/// The folder of a person's own, beside the settings file.
pub(crate) const FOLDER: &str = "themes";
const BYTES: u64 = 1 << 16;

/// A theme from a file, or why that file is none.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Named {
    pub(crate) name: SharedString,
    pub(crate) theme: Result<(Seeds, Colors), String>,
}

impl Named {
    fn new(name: &str, json: &[u8]) -> Self {
        let theme = serde_json::from_slice::<Seeds>(json).map_err(|error| error.to_string())
            .and_then(|seeds| seeds.checked().map(|()| seeds.clone()))
            .map(|seeds| {
                let colors = seeds.derive();
                (seeds, colors)
            });
        Self { name: SharedString::new(name), theme }
    }
}

/// The themes that come with the app and those in `dir`, blocking. A file of the same name takes the
/// place of one of the app's.
pub(crate) fn read(dir: &Path) -> Vec<Named> {
    let mut own: Vec<Named> = fs::read_dir(dir.join(FOLDER)).into_iter().flatten().flatten().filter_map(|entry| {
        let path = entry.path();
        let name = path.file_stem()?.to_str()?;
        if path.extension()? != "json" {
            return None;
        }
        match crate::settings::read_config(&path, BYTES) {
            Ok(Some(bytes)) => Some(Named::new(name, &bytes)),
            Ok(None) => None,
            Err(error) => Some(Named { name: SharedString::new(name), theme: Err(error.to_string()) }),
        }
    }).collect();
    own.sort_by(|a, b| a.name.cmp(&b.name));
    let bundled = BUNDLED.iter().filter(|(name, _)| own.iter().all(|theme| theme.name != *name));
    bundled.map(|(name, json)| Named::new(name, json.as_bytes())).chain(own.iter().cloned()).collect()
}

/// What the settings file holds under `custom`, and all of a theme's own file.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Seeds {
    pub(crate) background: String,
    pub(crate) accent: String,
    /// How far surfaces and text stand apart, from 0 to 100.
    pub(crate) contrast: f32,
    /// A tile's corner radius at 100% zoom, from 0 to [`ROUNDEST`].
    pub(crate) corners: f32,
    /// Colors that do not follow from the seeds, by the names in [`SLOTS`].
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) colors: BTreeMap<String, String>,
}

pub(crate) const ROUNDEST: f32 = 16.;

impl Default for Seeds {
    fn default() -> Self {
        Self {
            background: palette::css(GRAPHITE[index(palette::BOARD)]),
            accent: palette::css(GRAPHITE[index(palette::ACCENT)]),
            contrast: 50.,
            corners: palette::CORNER,
            colors: BTreeMap::new(),
        }
    }
}

/// A color by how light it looks, from 0 to 1, how colorful it is, and its hue in turns.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Oklch {
    pub(crate) l: f32,
    pub(crate) c: f32,
    pub(crate) h: f32,
}

/// The most colorful that a color can be picked.
pub(crate) const VIVID: f32 = 0.3;

fn to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn from_linear(v: f32) -> f32 {
    if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1. / 2.4) - 0.055 }
}

/// The gray, from 0 to 1 as a screen takes it, that looks as light as `l`. A step from one surface to
/// the next is as plain on black as on gray by this scale. In OKLCH the first ones above black
/// would not show.
pub(crate) fn gray(l: f32) -> f32 {
    from_linear(l.powi(3))
}

/// The lightness of a [`gray`].
pub(crate) fn lightness(gray: f32) -> f32 {
    to_linear(gray).cbrt()
}

impl Oklch {
    pub(crate) fn of(rgb: u32) -> Self {
        let [r, g, b] = [16, 8, 0].map(|shift| to_linear((rgb >> shift & 0xff) as f32 / 255.));
        let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
        let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
        let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
        let a = 1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s;
        let b = 0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s;
        Self {
            l: 0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
            c: a.hypot(b),
            h: (b.atan2(a) / std::f32::consts::TAU).rem_euclid(1.),
        }
    }

    /// As linear red, green and blue, which can lie outside what a screen shows.
    fn linear(self) -> [f32; 3] {
        let (sin, cos) = (self.h * std::f32::consts::TAU).sin_cos();
        let (a, b) = (self.c * cos, self.c * sin);
        let l = (self.l + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
        let m = (self.l - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
        let s = (self.l - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
        [
            4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
            -1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s,
            -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
        ]
    }

    /// The color a screen shows for it: as colorful as that lightness and hue can be there.
    pub(crate) fn rgb(self) -> u32 {
        let fits = |c: f32| Self { c, ..self }.linear().into_iter().all(|v| (-0.000_5..=1.000_5).contains(&v));
        let c = if fits(self.c) {
            self.c
        } else {
            let (mut low, mut high) = (0., self.c);
            for _ in 0..12 {
                let middle = (low + high) / 2.;
                if fits(middle) { low = middle } else { high = middle }
            }
            low
        };
        Self { c, ..self }.linear().into_iter().fold(0, |rgb, v| {
            rgb << 8 | (from_linear(v.clamp(0., 1.)) * 255.).round() as u32
        })
    }

    /// The nearest lightness, going on toward `end`, that reads at `ratio` on grounds of every one of
    /// `luminances`.
    fn read(self, luminances: &[f64], ratio: f64, end: f32) -> u32 {
        let reads = |l: f32| {
            let rgb = Self { l, ..self }.rgb();
            let own = luminance(rgb);
            luminances.iter().all(|&other| (own.max(other) + 0.05) / (own.min(other) + 0.05) >= ratio).then_some(rgb)
        };
        if let Some(rgb) = reads(self.l) {
            return rgb;
        }
        let (mut fails, mut passes) = (self.l, end);
        let mut best = reads(end).unwrap_or(if end > 0.5 { 0xffffff } else { 0 });
        for _ in 0..12 {
            let middle = (fails + passes) / 2.;
            match reads(middle) {
                Some(rgb) => (passes, best) = (middle, rgb),
                None => fails = middle,
            }
        }
        best
    }
}

/// The background that `rgb` stands for. On a middle gray neither light nor dark text has room for
/// the steps between surfaces, so one moves to the nearest that has.
fn board(rgb: u32) -> (Oklch, bool) {
    let mut board = Oklch::of(rgb);
    let dark = board.l < 0.6;
    board.l = if dark { board.l.min(DARKS) } else { board.l.max(LIGHTS) };
    board.c = board.c.min(TINT);
    (board, dark)
}

/// How light a background can be under light text, and how dark one can be under dark text.
pub(crate) const DARKS: f32 = 0.34;
pub(crate) const LIGHTS: f32 = 0.82;
/// The most colorful that a background can be.
pub(crate) const TINT: f32 = 0.08;
/// The [`gray`] of the lightest surface under light text.
const HIGHEST: f32 = 0.39;

impl Seeds {
    /// Whether its text is dark.
    pub(crate) fn light(&self) -> bool {
        !board(crate::settings::hex(&self.background).unwrap_or(0)).1
    }

    /// That each value can be used, or which cannot.
    pub(crate) fn checked(&self) -> Result<(), String> {
        for (name, color) in [("background", &self.background), ("accent", &self.accent)] {
            crate::settings::hex(color).ok_or_else(|| format!("{name}: {color} is not #rrggbb"))?;
        }
        for (name, value, most) in [("contrast", self.contrast, 100.), ("corners", self.corners, ROUNDEST)] {
            if !(0. ..=most).contains(&value) {
                return Err(format!("{name} is not from 0 to {most}"));
            }
        }
        crate::settings::named_colors(&self.colors).map(drop)
    }

    /// Every color of the theme.
    pub(crate) fn derive(&self) -> Colors {
        use palette::*;
        let hex = |text: &str| crate::settings::hex(text).unwrap_or(0);
        let (board, dark) = board(hex(&self.background));
        let model = if dark { &GRAPHITE } else { &PAPER };
        let mut colors = *model;
        let light = |slot: u32| Oklch::of(model[index(slot)]).l;
        let above = |slot: u32, base: u32| gray(light(slot)) - gray(light(base));

        // Surfaces and lines, as far from each other as in the model.
        let mut strength = 2_f32.powf(self.contrast / 50. - 1.);
        if dark {
            // Text needs room above the highest of them.
            strength = strength.min((HIGHEST - gray(board.l)) / above(HAIRLINE, BOARD));
        }
        // No tile is lighter than white: on a background near it, panels keep their part of the way there.
        let back = gray(board.l);
        let tile = (back + above(TILE, BOARD) * strength).min(1.);
        let step = |slot: u32| {
            let gray = match slot {
                BOARD | GRID_DOT => back + above(slot, BOARD) * strength,
                PANEL => back + (tile - back) * above(PANEL, BOARD) / above(TILE, BOARD),
                _ => tile + above(slot, TILE) * strength,
            };
            Oklch { l: lightness(gray.clamp(0., 1.)), ..board }
        };
        for surface in [BOARD, PANEL, TILE, HEADER, FLOATING, RAISED, HIGHLIGHT, HAIRLINE, GRID_DOT] {
            colors[index(surface)] = step(surface).rgb();
        }

        // Tints of a tile, whose hue says what they are.
        let accent = Oklch::of(hex(&self.accent));
        for tint in [ERROR_SURFACE, ADDED_SURFACE, REMOVED_SURFACE, FOUND, FOUND_CURRENT, SELECTED_TEXT] {
            let own = Oklch::of(model[index(tint)]);
            let (c, h) = if tint == SELECTED_TEXT { (accent.c.min(own.c), accent.h) } else { (own.c, own.h) };
            let l = lightness((tile + above(tint, TILE)).clamp(0., if dark { HIGHEST } else { 1. }));
            colors[index(tint)] = Oklch { l, c, h }.rgb();
        }

        let end = if dark { 1. } else { 0. };
        let ink = |l: f32| Oklch { l, c: board.c.min(0.012), h: board.h };
        let on = |colors: &Colors, slots: &[u32]| slots.iter().map(|&slot| luminance(colors[index(slot)])).collect::<Vec<_>>();
        let surfaces = on(&colors, &[BOARD, PANEL, TILE, HEADER, FLOATING, RAISED, HIGHLIGHT, ERROR_SURFACE]);
        let all = [&surfaces[..], &on(&colors, &[ADDED_SURFACE, REMOVED_SURFACE, FOUND, FOUND_CURRENT, SELECTED_TEXT])].concat();
        // Text goes toward the end of the scale as the contrast grows.
        let far = |slot: u32| light(slot) + (end - light(slot)) * (strength - 1.).clamp(-0.5, 1.) * 0.4;
        colors[index(INK)] = ink(far(INK)).read(&all, 7., end);
        colors[index(MUTED)] = ink(far(MUTED)).read(&surfaces, 4.5, end);
        for line in [OUTLINE, FOCUS_RING] {
            colors[index(line)] = ink(light(line)).read(&surfaces, 3., end);
        }
        colors[index(ACCENT)] = accent.read(&surfaces, 4.5, end);
        colors[index(REVEAL)] = Oklch::of(model[index(REVEAL)]).read(&surfaces, 3., end);
        for state in [STALE, ERROR, DONE, ASK, MARKED] {
            colors[index(state)] = Oklch::of(model[index(state)]).read(&surfaces, 4.5, end);
        }
        // Code is on its tile, in a note's block, and in a diff; a program's text only on its tile.
        for (texts, under) in [(&[COMMENT, STRING, NUMBER, KEYWORD, NAME][..], &[TILE, PANEL, ADDED_SURFACE, REMOVED_SURFACE][..]), (&ANSI[1..], &[TILE])] {
            let under = on(&colors, under);
            for &text in texts {
                colors[index(text)] = Oklch::of(model[index(text)]).read(&under, 4.5, end);
            }
        }
        for (mark, surface) in [(ADDED_MARK, ADDED_SURFACE), (REMOVED_MARK, REMOVED_SURFACE)] {
            colors[index(mark)] = Oklch::of(model[index(mark)]).read(&on(&colors, &[surface, TILE]), 4.5, end);
        }
        for (slot, color) in crate::settings::named_colors(&self.colors).unwrap_or_default() {
            colors[index(slot)] = color;
        }
        colors
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::SLOTS;

    #[test]
    fn a_color_goes_to_oklch_and_back() {
        for rgb in [0x000000, 0xffffff, 0x080808, 0x5c9dff, 0xff665c, 0x3ecf6b, 0x0b57c2, 0x123456, 0xfedcba] {
            let back = Oklch::of(rgb).rgb();
            let near = [16, 8, 0].iter().all(|&shift| (rgb >> shift & 0xff_u32).abs_diff(back >> shift & 0xff) <= 1);
            assert!(near, "#{rgb:06x} came back as #{back:06x}");
        }
    }

    #[test]
    fn a_color_no_screen_shows_keeps_its_lightness() {
        let vivid = Oklch { l: 0.7, c: 0.4, h: 0.4 };
        assert!((Oklch::of(vivid.rgb()).l - 0.7).abs() < 0.01);
    }

    #[test]
    fn every_theme_from_any_seeds_can_be_read() {
        for l in [0., 0.05, 0.13, 0.2, 0.3, 0.45, 0.6, 0.8, 0.9, 0.97, 1.] {
            for c in [0., 0.02, 0.1] {
                for h in [0., 0.25, 0.5, 0.75] {
                    for accent in [0x5c9dff, 0x101010, 0xffffff, 0xffe000, 0x4000ff, 0xff0000, 0x808080] {
                        for contrast in [0., 50., 100.] {
                            let seeds = Seeds {
                                background: palette::css(Oklch { l, c, h }.rgb()),
                                accent: palette::css(accent),
                                contrast,
                                ..Seeds::default()
                            };
                            palette::tests::check(&format!("{seeds:?}"), &seeds.derive());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_custom_theme_starts_as_graphite() {
        let colors = Seeds::default().derive();
        for (slot, (name, _)) in SLOTS.iter().enumerate() {
            let (custom, own) = (Oklch::of(colors[slot]).l, Oklch::of(GRAPHITE[slot]).l);
            assert!((custom - own).abs() < 0.03, "{name}: {custom} for {own}");
        }
    }

    #[test]
    fn the_bundled_themes_can_be_read_and_a_file_of_the_same_name_goes_first() {
        let dir = tempfile::tempdir().unwrap();
        for Named { name, theme } in read(dir.path()) {
            palette::tests::check(&name, &theme.unwrap().1);
        }
        fs::create_dir(dir.path().join(FOLDER)).unwrap();
        for (name, json) in [("ink.json", r##"{"background":"#102030"}"##), ("mine.json", "{}"), ("bad.json", r#"{"corners":90}"#), ("notes.txt", "{}")] {
            fs::write(dir.path().join(FOLDER).join(name), json).unwrap();
        }
        let themes = read(dir.path());
        let names: Vec<&str> = themes.iter().map(|theme| theme.name.as_ref()).collect();
        assert_eq!(names, ["hardcore", "ember", "bad", "ink", "mine"]);
        assert!(themes[2].theme.as_ref().unwrap_err().contains("corners"));
        assert_eq!(themes[3].theme.as_ref().unwrap().0.background, "#102030");
    }

    #[test]
    fn a_background_keeps_its_hue_in_every_surface_and_a_color_of_its_own_wins() {
        let mut seeds = Seeds { background: "#1a1020".into(), ..Seeds::default() };
        seeds.colors.insert("ansiRed".into(), "#f92672".into());
        let colors = seeds.derive();
        let hue = Oklch::of(0x1a1020).h;
        for surface in [palette::TILE, palette::HIGHLIGHT] {
            let shown = Oklch::of(colors[index(surface)]);
            assert!((shown.h - hue).abs() < 0.03 && shown.c > 0.01, "{shown:?}");
        }
        assert_eq!(colors[index(palette::ANSI_RED)], 0xf92672);
    }
}
