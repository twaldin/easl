//! Characters that a terminal draws itself, so that they fill their cells and meet: lines and boxes,
//! blocks and shades, braille, and Powerline's separators. A font draws them to its own height, which
//! leaves gaps between rows.

use crate::viewer::paint as paint_path;
use gpui::{Bounds, ContentMask, Corners, PathBuilder, Pixels, Point, Window, point, px, quad, size, transparent_black};

/// A cell in device pixels, and the width of a light line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Cell {
    pub(super) w: i32,
    pub(super) h: i32,
    pub(super) line: i32,
}

/// A rectangle in a cell, in device pixels: left, top, right, bottom.
pub(super) type Rect = [i32; 4];

/// The arms of `U+2500` to `U+257F`, up, right, down and left: `1` is a light line, `2` a heavy one,
/// `3` a double one, and `-` and `=` are light and heavy dashes. `....` is not made of straight arms.
const ARMS: &str = "\
.1.1 .2.2 1.1. 2.2. .-.- .=.= -.-. =.=. .-.- .=.= -.-. =.=. .11. .21. .12. .22. \
..11 ..12 ..21 ..22 11.. 12.. 21.. 22.. 1..1 1..2 2..1 2..2 111. 121. 211. 112. \
212. 221. 122. 222. 1.11 1.12 2.11 1.21 2.21 2.12 1.22 2.22 .111 .112 .211 .212 \
.121 .122 .221 .222 11.1 11.2 12.1 12.2 21.1 21.2 22.1 22.2 1111 1112 1211 1212 \
2111 1121 2121 2112 2211 1122 1221 2212 1222 2122 2221 2222 .-.- .=.= -.-. =.=. \
.3.3 3.3. .31. .13. .33. ..13 ..31 ..33 13.. 31.. 33.. 1..3 3..1 3..3 131. 313. \
333. 1.13 3.31 3.33 .313 .131 .333 13.3 31.1 33.3 1313 3131 3333 .... .... .... \
.... .... .... .... ...1 1... .1.. ..1. ...2 2... .2.. ..2. .2.1 1.2. .1.2 2.1. ";

/// Whether [`paint`] draws `ch`, whose edges are not straight.
pub(super) fn curved(ch: char) -> bool {
    matches!(ch, '\u{256D}'..='\u{2573}' | '\u{E0B0}'..='\u{E0BF}')
}

/// A [`curved`] character as rectangles, for a cell that is drawn too small to see its curve.
pub(super) fn corner(ch: char, w: f32, h: f32, line: f32) -> Vec<[f32; 4]> {
    let ([x, y], half) = ([w / 2., h / 2.], line / 2.);
    let (up, down) = ([x - half, 0., x + half, y], [x - half, y, x + half, h]);
    let (left, right) = ([0., y - half, x, y + half], [x, y - half, w, y + half]);
    match ch {
        '╭' => vec![down, right],
        '╮' => vec![down, left],
        '╯' => vec![up, left],
        '╰' => vec![up, right],
        '\u{E0B0}' | '\u{E0B4}' | '\u{E0B8}' | '\u{E0BC}' => vec![[0., 0., x, h]],
        '\u{E0B2}' | '\u{E0B6}' | '\u{E0BA}' | '\u{E0BE}' => vec![[x, 0., w, h]],
        _ => Vec::new(),
    }
}

/// Adds the rectangles that make up `ch` in `cell` to `out`, each with its strength in quarters.
/// False if `ch` is not made of rectangles.
pub(super) fn rects(ch: char, cell: Cell, out: &mut Vec<(Rect, u8)>) -> bool {
    let Cell { w, h, .. } = cell;
    let mut fill = |rect: Rect| out.push((rect, 4));
    // `n` eighths of a side.
    let part = |side: i32, n: i32| (side * n + 4) / 8;
    let (middle, center) = (part(h, 4), part(w, 4));
    match ch {
        '\u{2500}'..='\u{257F}' => {
            let at = (ch as usize - 0x2500) * 5;
            let arms = &ARMS.as_bytes()[at..at + 4];
            if arms == b"...." {
                return false;
            }
            if arms.iter().any(|arm| matches!(arm, b'-' | b'=')) {
                let count = match ch {
                    '\u{2504}'..='\u{2507}' => 3,
                    '\u{2508}'..='\u{250B}' => 4,
                    _ => 2,
                };
                dashes(arms, count, cell, &mut fill);
            } else {
                lines([arms[0], arms[1], arms[2], arms[3]], cell, &mut fill);
            }
        }
        '▀' => fill([0, 0, w, middle]),
        '\u{2581}'..='\u{2588}' => fill([0, part(h, 0x2588 - ch as i32), w, h]),
        '\u{2589}'..='\u{258F}' => fill([0, 0, part(w, 0x2590 - ch as i32), h]),
        '▐' => fill([center, 0, w, h]),
        '░' => out.push(([0, 0, w, h], 1)),
        '▒' => out.push(([0, 0, w, h], 2)),
        '▓' => out.push(([0, 0, w, h], 3)),
        '▔' => fill([0, 0, w, part(h, 1)]),
        '▕' => fill([part(w, 7), 0, w, h]),
        '\u{2596}'..='\u{259F}' => {
            // Upper left, upper right, lower left and lower right.
            const QUARTERS: [u8; 10] = [0b0010, 0b0001, 0b1000, 0b1011, 0b1001, 0b1110, 0b1101, 0b0100, 0b0110, 0b0111];
            let quarters = QUARTERS[ch as usize - 0x2596];
            for (bit, rect) in [
                (0b1000, [0, 0, center, middle]), (0b0100, [center, 0, w, middle]),
                (0b0010, [0, middle, center, h]), (0b0001, [center, middle, w, h]),
            ] {
                if quarters & bit != 0 {
                    fill(rect);
                }
            }
        }
        '\u{2800}'..='\u{28FF}' => {
            // The dots' bits go down the left column, down the right one, and then along the last row.
            const DOTS: [(i32, i32); 8] = [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (0, 3), (1, 3)];
            let side = (w / 4).min(h / 8).max(1);
            for (bit, (col, row)) in DOTS.into_iter().enumerate() {
                if ch as u32 & 1 << bit != 0 {
                    let (x, y) = ((2 * col + 1) * w / 4 - side / 2, (2 * row + 1) * h / 8 - side / 2);
                    fill([x, y, x + side, y + side]);
                }
            }
        }
        _ => return false,
    }
    true
}

fn dashes(arms: &[u8], count: i32, Cell { w, h, line }: Cell, fill: &mut impl FnMut(Rect)) {
    let upright = arms[0] != b'.';
    let thick = if arms.contains(&b'=') { 2 * line } else { line };
    let (length, across) = if upright { (h, w) } else { (w, h) };
    let side = (across - thick) / 2;
    for n in 0..count {
        let (from, to) = (n * length / count, (n + 1) * length / count);
        let to = to - ((to - from) / 3).max(1);
        fill(if upright { [side, from, side + thick, to] } else { [from, side, to, side + thick] });
    }
}

/// Draws the arms of a box character. Where they meet, each goes on until it joins the others: a
/// light arm ends at the near line of a double one, and double arms turn into each other.
fn lines([up, right, down, left]: [u8; 4], Cell { w, h, line }: Cell, fill: &mut impl FnMut(Rect)) {
    // Along each axis: the edges of a double line, a light line and a heavy line about the middle.
    let edges = |side: i32| {
        let light = (side - line) / 2;
        let heavy = (side - 2 * line) / 2;
        ([light - line, light, light + line, light + 2 * line], [heavy, heavy + 2 * line])
    };
    let ([x0, x1, x2, x3], [x4, x5]) = edges(w);
    let ([y0, y1, y2, y3], [y4, y5]) = edges(h);
    // How far an arm reaches past the middle, by the arms that cross it: to the near and the far
    // side of their lines. `own` and `across` are the arms opposite each other.
    let reach = |a: u8, b: u8, own: u8, across: u8, light: [i32; 2], heavy: [i32; 2], double: [i32; 2]| {
        if a == b'2' || b == b'2' {
            heavy
        } else if a != b || own == across {
            if a == b'3' || b == b'3' { double } else { light }
        } else if a == b'.' {
            light
        } else {
            [light[1], light[0]]
        }
    };
    let [top, bottom] = reach(left, right, up, down, [y1, y2], [y4, y5], [y0, y3]);
    let [start, end] = reach(up, down, left, right, [x1, x2], [x4, x5], [x0, x3]);
    match up {
        b'1' => fill([x1, 0, x2, bottom]),
        b'2' => fill([x4, 0, x5, bottom]),
        b'3' => {
            fill([x0, 0, x1, if left == b'3' { y1 } else { bottom }]);
            fill([x2, 0, x3, if right == b'3' { y1 } else { bottom }]);
        }
        _ => {}
    }
    match down {
        b'1' => fill([x1, top, x2, h]),
        b'2' => fill([x4, top, x5, h]),
        b'3' => {
            fill([x0, if left == b'3' { y2 } else { top }, x1, h]);
            fill([x2, if right == b'3' { y2 } else { top }, x3, h]);
        }
        _ => {}
    }
    match left {
        b'1' => fill([0, y1, end, y2]),
        b'2' => fill([0, y4, end, y5]),
        b'3' => {
            fill([0, y0, if up == b'3' { x1 } else { end }, y1]);
            fill([0, y2, if down == b'3' { x1 } else { end }, y3]);
        }
        _ => {}
    }
    match right {
        b'1' => fill([start, y1, w, y2]),
        b'2' => fill([start, y4, w, y5]),
        b'3' => {
            fill([if up == b'3' { x2 } else { start }, y0, w, y1]);
            fill([if down == b'3' { x2 } else { start }, y2, w, y3]);
        }
        _ => {}
    }
}

/// Paints a [`curved`] character over the cell at `bounds`, whose light lines are `line` wide and
/// begin at `lines`: an upright one's left, and a level one's top.
pub(super) fn paint(ch: char, bounds: Bounds<Pixels>, lines: Point<Pixels>, line: Pixels, color: u32, window: &mut Window) {
    let (w, h) = (bounds.size.width, bounds.size.height);
    let at = |x: f32, y: f32| bounds.origin + point(w * x, h * y);
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        // The corner of a box whose other sides are outside the cell.
        let round = |window: &mut Window, bounds: Bounds<Pixels>, radius: Pixels, solid: bool| {
            let color = crate::palette::rgb(color);
            let (inside, edge) = if solid { (color.into(), px(0.)) } else { (transparent_black(), line) };
            window.paint_quad(quad(bounds, Corners::all(radius), inside, edge, color, Default::default()));
        };
        let polygon = |window: &mut Window, points: &[(f32, f32)]| {
            let mut path = PathBuilder::fill();
            path.add_polygon(&points.iter().map(|&(x, y)| at(x, y)).collect::<Vec<_>>(), true);
            paint_path(window, path.build(), color);
        };
        let stroke = |window: &mut Window, points: &[(f32, f32)]| {
            let mut path = PathBuilder::stroke(line);
            path.move_to(at(points[0].0, points[0].1));
            for &(x, y) in &points[1..] {
                path.line_to(at(x, y));
            }
            paint_path(window, path.build(), color);
        };
        match ch {
            '╭' | '╮' | '╯' | '╰' => {
                let Point { x, y } = lines - bounds.origin;
                let (right, below) = (matches!(ch, '╭' | '╰'), matches!(ch, '╭' | '╮'));
                let radius = if right { w - x } else { x + line };
                let side = size(w * 3., h * 3.);
                let origin = point(
                    if right { x } else { x + line - side.width },
                    if below { y } else { y + line - side.height },
                );
                round(window, Bounds::new(bounds.origin + origin, side), radius, false);
            }
            '╱' => stroke(window, &[(0., 1.), (1., 0.)]),
            '╲' => stroke(window, &[(0., 0.), (1., 1.)]),
            '╳' => {
                stroke(window, &[(0., 1.), (1., 0.)]);
                stroke(window, &[(0., 0.), (1., 1.)]);
            }
            '\u{E0B0}' => polygon(window, &[(0., 0.), (1., 0.5), (0., 1.)]),
            '\u{E0B1}' => stroke(window, &[(0., 0.), (1., 0.5), (0., 1.)]),
            '\u{E0B2}' => polygon(window, &[(1., 0.), (0., 0.5), (1., 1.)]),
            '\u{E0B3}' => stroke(window, &[(1., 0.), (0., 0.5), (1., 1.)]),
            '\u{E0B4}'..='\u{E0B7}' => {
                let radius = (h / 2.).min(w);
                let left = if ch < '\u{E0B6}' { -h } else { px(0.) };
                let side = size(h + w, h);
                let solid = matches!(ch, '\u{E0B4}' | '\u{E0B6}');
                round(window, Bounds::new(bounds.origin + point(left, px(0.)), side), radius, solid);
            }
            '\u{E0B8}' => polygon(window, &[(0., 0.), (1., 1.), (0., 1.)]),
            '\u{E0BA}' => polygon(window, &[(1., 0.), (1., 1.), (0., 1.)]),
            '\u{E0BC}' => polygon(window, &[(0., 0.), (1., 0.), (0., 1.)]),
            '\u{E0BE}' => polygon(window, &[(0., 0.), (1., 0.), (1., 1.)]),
            '\u{E0B9}' | '\u{E0BF}' => stroke(window, &[(0., 0.), (1., 1.)]),
            _ => stroke(window, &[(0., 1.), (1., 0.)]),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const CELL: Cell = Cell { w: 9, h: 17, line: 1 };

    /// Which pixels of `CELL` `ch` covers.
    fn drawn(ch: char) -> Vec<Vec<bool>> {
        let mut out = Vec::new();
        assert!(rects(ch, CELL, &mut out), "{ch}");
        let mut pixels = vec![vec![false; CELL.w as usize]; CELL.h as usize];
        for ([left, top, right, bottom], _) in out {
            assert!(0 <= left && left < right && right <= CELL.w, "{ch}: {left}..{right}");
            assert!(0 <= top && top < bottom && bottom <= CELL.h, "{ch}: {top}..{bottom}");
            for row in &mut pixels[top as usize..bottom as usize] {
                row[left as usize..right as usize].fill(true);
            }
        }
        pixels
    }

    #[test]
    fn every_line_reaches_the_edges_of_its_arms_and_no_other() {
        for ch in ('\u{2500}'..='\u{257F}').filter(|ch| !curved(*ch)) {
            let at = (ch as usize - 0x2500) * 5;
            let arms = &ARMS.as_bytes()[at..at + 4];
            let pixels = drawn(ch);
            // How much of each side the character touches: a dash ends before the far side.
            let sides = [
                pixels[0].iter().filter(|on| **on).count(),
                pixels.iter().filter(|row| row[CELL.w as usize - 1]).count(),
                pixels[CELL.h as usize - 1].iter().filter(|on| **on).count(),
                pixels.iter().filter(|row| row[0]).count(),
            ];
            for (side, (&arm, touched)) in arms.iter().zip(sides).enumerate() {
                let expected = match arm {
                    b'.' => 0,
                    b'1' => 1,
                    b'2' | b'3' => 2,
                    _ if side == 1 || side == 2 => 0,
                    b'-' => 1,
                    _ => 2,
                };
                assert_eq!(touched, expected, "{ch} at side {side}");
            }
        }
    }

    #[test]
    fn the_arms_of_a_box_are_one_piece() {
        for ch in "┼┌┤╋╂╪╫╬╔╗╚╝╠╣╦╩╒╓╡╨┡╆".chars() {
            let mut pixels = drawn(ch);
            // Each line of a double arm may stand alone, so count pieces only up to its four corners.
            let mut pieces = 0;
            for y in 0..CELL.h as usize {
                for x in 0..CELL.w as usize {
                    if !pixels[y][x] {
                        continue;
                    }
                    pieces += 1;
                    let mut next = vec![(x, y)];
                    while let Some((x, y)) = next.pop() {
                        if !std::mem::take(&mut pixels[y][x]) {
                            continue;
                        }
                        for (x, y) in [(x.wrapping_sub(1), y), (x + 1, y), (x, y.wrapping_sub(1)), (x, y + 1)] {
                            if pixels.get(y).and_then(|row| row.get(x)) == Some(&true) {
                                next.push((x, y));
                            }
                        }
                    }
                }
            }
            let expected = match ch {
                '╬' => 4,
                '╠' | '╣' | '╦' | '╩' => 3,
                '╔' | '╗' | '╚' | '╝' => 2,
                _ => 1,
            };
            assert_eq!(pieces, expected, "{ch}");
        }
    }

    #[test]
    fn blocks_fill_their_part_of_the_cell_and_braille_its_dots() {
        let covered = |ch| drawn(ch).iter().flatten().filter(|on| **on).count();
        assert_eq!(covered('█'), 9 * 17);
        assert_eq!(covered('▀') + covered('▄'), 9 * 17);
        assert_eq!(covered('▌') + covered('▐'), 9 * 17);
        assert_eq!(covered('▚') + covered('▞'), 9 * 17);
        assert_eq!(covered('▙') + covered('▝'), 9 * 17);
        assert_eq!(covered('⣿'), 8 * covered('⠁'));
        assert!(!rects('x', CELL, &mut Vec::new()) && !rects('╭', CELL, &mut Vec::new()));
    }
}
