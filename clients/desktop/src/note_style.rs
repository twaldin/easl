//! How the text of a note is set: its sizes, its lines, and the space between its blocks, as the Mac app
//! has them, so that a note fits the same tile in both. Reading, typing and measuring all take them from
//! here. Lengths are in pixels at 100%.
use super::note_markdown::{BOLD, CODE};
use crate::settings;
use easl_desktop::NoteKind;
use gpui::{FontWeight, SharedString, TextSystem, font, px};
use std::sync::{Arc, LazyLock, RwLock};

/// From the edge of a note's tile to its text, and from its title bar to its first line. The edge of the
/// tile is the first pixel of the one at the side.
pub(super) const SIDE: f64 = 9.;
pub(super) const TOP: f64 = 10.;
/// What a quotation and the text of a code block are moved in, and where the bar of a quotation is.
pub(super) const QUOTE: u16 = 14;
pub(super) const CODE_INSET: u16 = 10;
/// The band behind code reaches this far above and below its lines.
pub(super) const CODE_BAND: f32 = 4.;
/// The line over the code of a file, which says where it is from, and how high it is with the space and the
/// rule under it.
pub(super) const CAPTION: Style = Style { size: 10.5, line: 14, weight: FontWeight::MEDIUM, before: 2, after: 0 };
pub(super) const CAPTION_ROW: f32 = 20.;
/// Between a list's mark and its text.
pub(super) const MARK_GAP: u16 = 4;
/// Between two columns of a table, before the first, and the least that a column is squeezed to.
pub(super) const COLUMN_GAP: u16 = 18;
pub(super) const TABLE_INSET: u16 = 4;
pub(super) const LEAST_COLUMN: f32 = 36.;
/// Between two rows of a table.
pub(super) const ROW_GAP: u16 = 2;
/// A second blank line where the note is typed, which has no height where it is read.
pub(super) const BLANK: f32 = 8.;

#[derive(Clone, Copy)]
pub(super) struct Style {
    pub(super) size: f32,
    pub(super) line: u16,
    pub(super) weight: FontWeight,
    /// The space before it, and after it.
    pub(super) before: u16,
    pub(super) after: u16,
}

impl Style {
    pub(super) const fn of(kind: NoteKind) -> Self {
        let (size, line, weight, before, after) = match kind {
            NoteKind::Heading(1) => (20., 25, FontWeight::SEMIBOLD, 6, 6),
            NoteKind::Heading(2) => (17., 21, FontWeight::SEMIBOLD, 6, 6),
            NoteKind::Heading(3) => (15., 19, FontWeight::SEMIBOLD, 3, 6),
            NoteKind::Heading(_) | NoteKind::Underline(_) => (13., 17, FontWeight::SEMIBOLD, 3, 6),
            NoteKind::Code => (11.5, 14, FontWeight::NORMAL, 2, 8),
            NoteKind::Rule => (13., 17, FontWeight::NORMAL, 0, 8),
            NoteKind::Prose | NoteKind::Blank => (13., 17, FontWeight::NORMAL, 0, 6),
        };
        Self { size, line, weight, before, after }
    }

    /// The size of code within its text.
    pub(super) fn code(&self) -> f32 {
        self.size * 0.9
    }
}

/// How wide the mark of a list item is: a number, a box, both, or a dot.
pub(super) fn mark_width(letters: u8, task: bool) -> u16 {
    let number = if letters > 1 { 22 + 8 * u16::from(letters.saturating_sub(3)) } else { 0 };
    number + if task { 20 } else if number == 0 { 14 } else { 0 }
}

/// The widths of the characters of the note's fonts, in parts of the size. A note wraps by them, on
/// whatever thread reads it, and shapes only the lines that show.
pub(super) struct Widths {
    fonts: [SharedString; 2],
    /// Up to U+024F, in the regular weight and in that of headings.
    text: [Box<[f32]>; 2],
    mono: f32,
    /// Tells a note that was wrapped by others.
    pub(super) version: u32,
}

const LETTERS: usize = 0x250;
/// Those of Inter, the app's own font, from the space to the tilde, in thousandths.
const INTER: [[u16; 95]; 2] = [
    [
        281, 288, 466, 633, 642, 982, 644, 300, 365, 365, 501, 662, 288, 460, 288, 360, 631, 407, 610, 618, 646, 593, 620, 566, 619,
        620, 288, 302, 662, 662, 662, 511, 966, 690, 654, 730, 722, 601, 590, 746, 743, 269, 571, 672, 565, 903, 753, 765, 639, 765,
        644, 642, 646, 744, 690, 985, 682, 679, 629, 365, 360, 365, 471, 456, 323, 562, 612, 571, 612, 583, 370, 613, 591, 242, 242,
        549, 242, 876, 591, 600, 612, 612, 376, 528, 327, 591, 562, 818, 546, 562, 552, 426, 333, 426, 662,
    ],
    [
        252, 321, 523, 644, 650, 1004, 663, 326, 373, 373, 540, 673, 319, 465, 319, 379, 660, 423, 623, 636, 666, 612, 640, 576, 640,
        640, 319, 329, 673, 673, 673, 543, 999, 728, 659, 737, 722, 605, 588, 749, 746, 277, 580, 703, 565, 922, 759, 769, 645, 773,
        652, 650, 660, 736, 728, 1020, 720, 713, 652, 373, 379, 373, 481, 469, 351, 574, 624, 583, 624, 591, 389, 625, 612, 262, 262,
        569, 262, 900, 612, 609, 624, 624, 397, 549, 353, 612, 587, 839, 569, 588, 566, 455, 359, 455, 673,
    ],
];

static WIDTHS: LazyLock<RwLock<Arc<Widths>>> = LazyLock::new(|| {
    let table = |known: &[u16; 95]| {
        (0..LETTERS).map(|at| at.checked_sub(32).and_then(|at| known.get(at)).map_or(0.6, |&width| f32::from(width) / 1000.)).collect()
    };
    let fonts = [SharedString::new_static(settings::UI), SharedString::new_static(settings::MONO)];
    RwLock::new(Arc::new(Widths { fonts, text: INTER.each_ref().map(table), mono: 0.6, version: 0 }))
});

/// Measures the fonts of the settings, if they are not those that notes wrap by.
pub(super) fn measure(text: &TextSystem) {
    let fonts = [settings::ui_font(), settings::mono()];
    let known = widths();
    if known.fonts == fonts {
        return;
    }
    let of = |family: &SharedString, weight| {
        let mut font = font(family.clone());
        font.weight = weight;
        let id = text.resolve_font(&font);
        move |c: char| text.advance(id, px(1000.), c).map_or(0.6, |size| f32::from(size.width) / 1000.)
    };
    let table = |weight| {
        let width = of(&fonts[0], weight);
        (0..LETTERS as u32).map(|c| char::from_u32(c).filter(|c| !c.is_control()).map_or(0., &width)).collect()
    };
    let (text, mono) = ([FontWeight::NORMAL, FontWeight::SEMIBOLD].map(table), of(&fonts[1], FontWeight::NORMAL)('M'));
    *WIDTHS.write().unwrap() = Arc::new(Widths { text, mono, version: known.version + 1, fonts });
}

pub(super) fn widths() -> Arc<Widths> {
    WIDTHS.read().unwrap().clone()
}

impl Widths {
    /// How wide `cluster` is in a text of `style` with `marks`. In a `table` all digits are as wide as
    /// the widest.
    pub(super) fn of(&self, cluster: &str, style: &Style, mono: bool, marks: u8, table: bool) -> f32 {
        let Some(first) = cluster.chars().next() else { return 0. };
        let wide = match u32::from(first) {
            // An emoji of a character that is also text.
            _ if cluster.contains('\u{fe0f}') => Some(1.3),
            0x1f000.. => Some(1.3),
            0x2e80..=0xffef => Some(1.05),
            _ => None,
        };
        if mono || marks & CODE != 0 {
            let size = if mono { style.size } else { style.code() };
            return wide.unwrap_or(self.mono) * size;
        }
        let bold = marks & BOLD != 0 || style.weight.0 > FontWeight::NORMAL.0;
        let letter = if table && first.is_ascii_digit() { '0' } else { first };
        wide.or_else(|| self.text[usize::from(bold)].get(letter as usize).copied()).unwrap_or(match first {
            '\u{2018}'..='\u{201f}' => 0.5,
            '\u{2014}' | '\u{2026}' | '\u{2190}'..='\u{21ff}' => 1.,
            _ => 0.75,
        }) * style.size
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn the_widths_that_notes_wrap_by_are_those_of_the_font_that_draws_them() {
        gpui_platform::headless().run(|cx| {
            settings::add_fonts(cx);
            let text = cx.text_system();
            for (weight, known) in [FontWeight::NORMAL, FontWeight::SEMIBOLD].into_iter().zip(INTER) {
                let mut font = font(settings::UI);
                font.weight = weight;
                let id = text.resolve_font(&font);
                for (c, width) in (' '..='~').zip(known) {
                    let drawn = text.advance(id, px(1000.), c).unwrap().width;
                    assert!((f32::from(drawn) - f32::from(width)).abs() < 2., "{c} at {weight:?}: {drawn}");
                }
            }
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }
}
