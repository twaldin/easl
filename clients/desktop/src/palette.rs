//! Neutral chrome and semantic accents for the viewer, and the Mac palette for artwork.

use easl_desktop::DrawingColor;

/// A neutral gray: `value` in each of red, green and blue.
const fn gray(value: u8) -> u32 {
    value as u32 * 0x01_01_01
}

// Surfaces, darkest first. Each one sits a step above the one it is drawn on.

/// The canvas behind everything on the board.
pub(crate) const BOARD: u32 = gray(0x08);
pub(crate) const GRID_DOT: u32 = gray(0x30);
/// Groups, the Needs-you drawer, the footer, the wells that hold an ask's options, and the
/// interior of a semi-filled shape.
pub(crate) const PANEL: u32 = gray(0x10);
/// Tile bodies, drawer rows, notices on the canvas, a solid shape's interior, and an arrow's
/// caption chip.
pub(crate) const TILE: u32 = gray(0x19);
/// Raised chrome: tile headers, context chips, and model badges.
pub(crate) const RAISED: u32 = gray(0x24);
/// The drawer row that the keyboard highlights.
pub(crate) const HIGHLIGHT: u32 = gray(0x2e);

// Lines.

/// The 1 px edge of a titled tile, drawer row, notice, drawer, or footer. It only sharpens an edge
/// that a surface step or text already marks, so it stays as quiet as a macOS separator.
pub(crate) const HAIRLINE: u32 = gray(0x30);
/// Group frames, default drawing outlines, and the edge of an untitled tile.
pub(crate) const OUTLINE: u32 = gray(0x73);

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
/// The ring around the highlighted drawer row and the field that has the keys, and its caret.
pub(crate) const FOCUS_RING: u32 = gray(0x8a);

// Ink.

/// Titles, questions, labels, and the footer's status.
pub(crate) const INK: u32 = gray(0xed);
/// Previews, askers, reasons, expiry, inert context, and key hints.
pub(crate) const MUTED: u32 = gray(0xa3);

// Accents.

/// Selection, the recommended option, context that leads to a tile, and the Needs-you count.
pub(crate) const ACCENT: u32 = 0xa4c9ff;
pub(crate) const REVEAL: u32 = 0xbf5af2;
/// Behind selected text in a field: the selection's accent, dimmed for its ink to read on it.
pub(crate) const SELECTED_TEXT: u32 = 0x434e5e;
/// What no longer matches the host: a view that no longer follows it, and an answer or a note
/// composed for what it has since changed.
pub(crate) const STALE: u32 = 0xffb340;
/// A board that could not be read, on its notice's title and edge, and an answer or a note save
/// that failed.
pub(crate) const ERROR: u32 = 0xff6961;
/// Behind the notice for a board that could not be read.
pub(crate) const ERROR_SURFACE: u32 = 0x2b1414;

#[cfg(test)]
fn channels(color: u32) -> [u8; 3] {
    [(color >> 16) as u8, (color >> 8) as u8, color as u8]
}

/// WCAG 2 relative luminance of an sRGB color.
#[cfg(test)]
fn luminance(color: u32) -> f64 {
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

    const NEUTRALS: [(&str, u32); 11] = [
        ("BOARD", BOARD),
        ("GRID_DOT", GRID_DOT),
        ("PANEL", PANEL),
        ("TILE", TILE),
        ("RAISED", RAISED),
        ("HIGHLIGHT", HIGHLIGHT),
        ("HAIRLINE", HAIRLINE),
        ("OUTLINE", OUTLINE),
        ("FOCUS_RING", FOCUS_RING),
        ("INK", INK),
        ("MUTED", MUTED),
    ];

    #[test]
    fn neutral_surfaces_lines_and_ink_have_no_tint() {
        for (name, color) in NEUTRALS {
            let [r, g, b] = channels(color);
            assert!(r == g && g == b, "{name} #{color:06x} is tinted");
        }
    }

    #[test]
    fn surfaces_step_up_from_the_board_in_the_spec_values() {
        assert_eq!(
            [BOARD, PANEL, TILE, RAISED, INK],
            [0x080808, 0x101010, 0x191919, 0x242424, 0xededed]
        );
        let stack = [BOARD, PANEL, TILE, RAISED, HIGHLIGHT, HAIRLINE];
        for pair in stack.windows(2) {
            assert!(
                luminance(pair[0]) < luminance(pair[1]),
                "#{:06x} is not darker than #{:06x}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn text_meets_wcag_aa_on_every_surface_it_sits_on() {
        let surfaces = [BOARD, PANEL, TILE, RAISED, HIGHLIGHT, ERROR_SURFACE];
        let pairs = surfaces
            .iter()
            .flat_map(|&surface| [INK, MUTED, ACCENT].map(|ink| (ink, surface)))
            .chain([
                (STALE, PANEL),
                // An answer's notice and failure sit on its highlighted row.
                (STALE, HIGHLIGHT),
                (ERROR, PANEL),
                (ERROR, HIGHLIGHT),
                (ERROR, ERROR_SURFACE),
                // Selected text in a field.
                (INK, SELECTED_TEXT),
            ]);
        for (ink, surface) in pairs {
            let ratio = contrast(ink, surface);
            assert!(
                ratio >= 4.5,
                "#{ink:06x} on #{surface:06x} is {ratio:.2}:1, under 4.5:1"
            );
        }
    }

    #[test]
    fn rings_outlines_and_frames_meet_wcag_non_text_contrast() {
        // Selection rings and outlines on the canvas, where shapes and arrows cross every surface.
        let canvas = [BOARD, PANEL, TILE, RAISED]
            .iter()
            .flat_map(|&surface| [(ACCENT, surface), (OUTLINE, surface)]);
        // Rings in the drawer: a selected or highlighted row on the panel, and the recommended
        // option's ring between its well and the row.
        let drawer = [PANEL, TILE, HIGHLIGHT]
            .iter()
            .map(|&surface| (ACCENT, surface))
            .chain([(FOCUS_RING, PANEL), (FOCUS_RING, HIGHLIGHT)]);
        // A field's caret, on the tile of the editor's fields and the panel of an answer's note.
        let caret = [(FOCUS_RING, TILE), (FOCUS_RING, PANEL)];
        let pairs = canvas
            .chain(drawer)
            .chain(caret)
            .chain([(ERROR, BOARD), (ERROR, ERROR_SURFACE)]);
        for (line, surface) in pairs {
            let ratio = contrast(line, surface);
            assert!(
                ratio >= 3.,
                "#{line:06x} on #{surface:06x} is {ratio:.2}:1, under 3:1"
            );
        }
    }

    #[test]
    fn shape_interiors_and_arrow_captions_keep_their_strokes_and_text_readable() {
        // A shape's interior is one step up from what it is drawn on, and is never lighter than
        // a tile.
        assert!(luminance(BOARD) < luminance(PANEL) && luminance(PANEL) < luminance(TILE));
        for fill in [PANEL, TILE] {
            for (name, ink, minimum) in [
                ("INK", INK, 4.5),
                ("MUTED", MUTED, 4.5),
                ("OUTLINE", OUTLINE, 3.),
            ] {
                let ratio = contrast(ink, fill);
                assert!(
                    ratio >= minimum,
                    "{name} on a #{fill:06x} interior is {ratio:.2}:1, under {minimum}:1"
                );
            }
        }
    }
}
