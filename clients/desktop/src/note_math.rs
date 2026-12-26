use super::miniature::Pen;
use super::zoom_text::scaled;
use crate::palette::{INK, rgb};
use easl_desktop::Frame;
use gpui::{
    Bounds, DecorationRun, Div, FontStyle, SharedString, TextAlign, TextRun, canvas, div, fill, font, point,
    prelude::*, px, size,
};
use std::{borrow::Cow, collections::HashMap, ops::Range, sync::Arc};

pub(super) struct Span<'a> {
    pub(super) range: Range<usize>,
    pub(super) latex: &'a str,
    pub(super) display: bool,
}

pub(super) fn spans(text: &str) -> Vec<Span<'_>> {
    let mut found = Vec::new();
    if !text.contains('$') {
        return found;
    }
    let mut opening: Option<Range<usize>> = None;
    for special in Specials::new(text) {
        let run = match special {
            Special::Dollars(run) if run.len() <= 2 => run,
            Special::EscapedDollar(_) => continue,
            Special::LineBreak if opening.as_ref().is_some_and(|run| run.len() == 2) => continue,
            _ => {
                opening = None;
                continue;
            }
        };
        let display = run.len() == 2;
        let after = text[run.end..].chars().next();
        if let Some(open) = opening.take().filter(|open| open.len() == run.len()) {
            let body = &text[open.end..run.start];
            let latex = body.trim();
            if !latex.is_empty()
                && (display || (body == latex && !after.is_some_and(char::is_numeric)))
            {
                found.push(Span { range: open.start..run.end, latex, display });
                continue;
            }
        }
        if after.is_some_and(|ch| display || !ch.is_whitespace()) {
            opening = Some(run);
        }
    }
    found
}

pub(super) fn literal_dollars(text: &str, mut removed: impl FnMut(usize)) -> Cow<'_, str> {
    if !text.contains(r"\$") {
        return Cow::Borrowed(text);
    }
    let mut previous = 0;
    let mut decoded = String::new();
    for special in Specials::new(text) {
        if let Special::EscapedDollar(at) = special {
            removed(at - 1);
            decoded.push_str(&text[previous..at - 1]);
            previous = at;
        }
    }
    if previous == 0 {
        return Cow::Borrowed(text);
    }
    decoded.push_str(&text[previous..]);
    Cow::Owned(decoded)
}

enum Special {
    Dollars(Range<usize>),
    EscapedDollar(usize),
    Code,
    LineBreak,
}

struct Specials<'a> {
    bytes: &'a [u8],
    at: usize,
    code_ends: HashMap<usize, usize>,
}

impl<'a> Specials<'a> {
    fn new(text: &'a str) -> Self {
        let bytes = text.as_bytes();
        let mut code_ends = HashMap::new();
        let mut by_length = HashMap::new();
        let mut before = bytes.len();
        while let Some(last) = bytes[..before].iter().rposition(|&byte| byte == b'`') {
            let end = last + 1;
            let len = bytes[..end].iter().rev().take_while(|&&byte| byte == b'`').count();
            let start = end - len;
            let slashes = bytes[..start].iter().rev().take_while(|&&byte| byte == b'\\').count();
            let escaped = slashes % 2;
            // A slash can escape the first tick of an opener, but never a tick inside code.
            if let Some(&close) = by_length.get(&(len - escaped)) {
                code_ends.insert(start + escaped, close);
            }
            by_length.insert(len, end);
            before = start;
        }
        Self { bytes, at: 0, code_ends }
    }
}

impl Iterator for Specials<'_> {
    type Item = Special;

    fn next(&mut self) -> Option<Special> {
        while let Some(&byte) = self.bytes.get(self.at) {
            let start = self.at;
            self.at += 1;
            match byte {
                b'\\' => match self.bytes.get(self.at).copied() {
                    Some(b'$') => {
                        self.at += 1;
                        return Some(Special::EscapedDollar(start + 1));
                    }
                    Some(b'\\' | b'`') => self.at += 1,
                    _ => {}
                },
                b'`' => {
                    if let Some(&end) = self.code_ends.get(&start) {
                        self.at = end;
                        return Some(Special::Code);
                    }
                    while self.bytes.get(self.at) == Some(&byte) {
                        self.at += 1;
                    }
                }
                b'$' => {
                    while self.bytes.get(self.at) == Some(&byte) {
                        self.at += 1;
                    }
                    return Some(Special::Dollars(start..self.at));
                }
                b'\r' | b'\n' => return Some(Special::LineBreak),
                _ => {}
            }
        }
        None
    }
}

/// That of the text around it.
const SIZE: f32 = 13.;
const MAX_BYTES: usize = 2048;
const MAX_STRUCTURE: usize = 256;
const MAX_FRAMES: usize = 16;
const MAX_WORK: usize = 128;

#[cfg(any(target_os = "macos", target_os = "windows"))]
const MATH_FONT: &str = "Times New Roman";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const MATH_FONT: &str = "DejaVu Serif";

#[derive(Debug)]
pub(super) struct Formula {
    metrics: Metrics,
    marks: Arc<[Mark]>,
}

impl Formula {
    pub(super) fn parse(latex: &str, display: bool) -> Option<Self> {
        if latex.len() > MAX_BYTES
            || latex.bytes().filter(|&b| matches!(b, b'\\' | b'{' | b'[' | b'^' | b'_' | b'&')).count()
                > MAX_STRUCTURE
        {
            return None;
        }
        let mut parser = Parser { rest: latex, marks: Vec::new(), work: MAX_WORK };
        let style = Style { size: SIZE, display, variables: true };
        let mut layout = parser.row(style, 0, Stop::Cell)?;
        if parser.peek().is_some() && display {
            layout = parser.table(style, 0, layout, Columns::Aligned, None)?;
        }
        if parser.peek().is_some() || parser.marks.is_empty() {
            return None;
        }
        Some(Self { metrics: layout.metrics, marks: parser.marks.into() })
    }

    pub(super) fn width(&self) -> f32 {
        self.metrics.width.ceil()
    }

    pub(super) fn height(&self) -> f32 {
        (self.metrics.above + self.metrics.below).ceil()
    }

    /// How far below the middle of its line that of the formula is, so that both stand on one baseline.
    pub(super) fn baseline(&self) -> f32 {
        SIZE * 0.3 - (self.metrics.above - self.metrics.below) / 2.
    }

    /// How high its line is at least, which has it in the middle and then moves it to the baseline.
    pub(super) fn line(&self) -> f32 {
        self.height() + 2. * self.baseline().abs()
    }

    pub(super) fn scale_to(&self, width: u16) -> f32 {
        (f32::from(width.max(1)) / self.width()).min(1.)
    }

    /// Draws it in the picture of a tile, with its left top at `x` and `y`.
    pub(super) fn draw_small(&self, [x, y]: [f64; 2], scale: f64, pen: &mut Pen<'_>) {
        for mark in self.marks.iter() {
            let [x, y] = [x + f64::from(mark.x) * scale, y + f64::from(self.metrics.above + mark.y) * scale];
            match &mark.ink {
                Ink::Glyph { text, size, variable } => {
                    let style = pen.serif(MATH_FONT, *variable, [*size, glyph_height(*size)].map(|side| f64::from(side) * scale), INK);
                    pen.runs(text.clone(), vec![(text.len(), style.font, INK)], style, [x, y], 1000., 1, 0.);
                }
                Ink::Rule { width, height } => {
                    let [w, h] = [width, height].map(|side| f64::from(*side) * scale);
                    pen.fill(Frame { x, y, w, h: h.max(pen.point()) }, INK);
                }
            }
        }
    }

    pub(super) fn paint(&self, scale: f32) -> Div {
        let marks = self.marks.clone();
        let above = self.metrics.above;
        div().w(px(self.width() * scale)).h(px(self.height() * scale)).flex_none().child(
            canvas(|_, _, _| (), move |bounds, (), window, cx| {
                let regular = font(MATH_FONT);
                let mut italic = regular.clone();
                italic.style = FontStyle::Italic;
                let ink = rgb(INK);
                for mark in marks.iter() {
                    let origin = bounds.origin + point(px(mark.x * scale), px((above + mark.y) * scale));
                    match &mark.ink {
                        Ink::Glyph { text, size, variable } => {
                            let run = TextRun {
                                len: text.len(),
                                font: if *variable { italic.clone() } else { regular.clone() },
                                color: ink.into(),
                                background_color: None,
                                underline: None,
                                strikethrough: None,
                            };
                            let line = window.text_system().layout_line(text, px(*size), &[run], None);
                            let ink = DecorationRun {
                                len: text.len() as u32, color: ink.into(), background_color: None, underline: None, strikethrough: None,
                            };
                            let height = px(glyph_height(*size) * scale);
                            let _ = scaled(&line, scale).paint(origin, height, TextAlign::Left, None, &[ink], window, cx);
                        }
                        Ink::Rule { width, height } => {
                            // No zoom hides it.
                            let height = px((height * scale).max(1.));
                            window.paint_quad(fill(Bounds::new(origin, size(px(width * scale), height)), ink));
                        }
                    }
                }
            })
            .size_full(),
        )
    }
}

// Layout parts own disjoint ranges of paint marks. Composition moves their coordinates, not text.
struct Part {
    marks: Range<usize>,
    metrics: Metrics,
    limits: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct Metrics {
    width: f32,
    above: f32,
    below: f32,
}

#[derive(Debug)]
struct Mark {
    x: f32,
    y: f32,
    ink: Ink,
}

#[derive(Debug)]
enum Ink {
    Glyph { text: SharedString, size: f32, variable: bool },
    Rule { width: f32, height: f32 },
}

#[derive(Clone, Copy)]
struct Style {
    size: f32,
    variables: bool,
    display: bool,
}

impl Style {
    fn smaller(self, scale: f32) -> Self {
        Self { size: (self.size * scale).max(6.), display: false, ..self }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    Char(char),
    Command(&'a str),
}

impl<'a> Token<'a> {
    fn read(input: &'a str) -> Option<(Self, &'a str)> {
        let input = input.trim_start_matches(char::is_whitespace);
        let ch = input.chars().next()?;
        let rest = &input[ch.len_utf8()..];
        if ch == '\\' {
            let len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
            let len = if len == 0 { rest.chars().next().map_or(0, char::len_utf8) } else { len };
            Some((Self::Command(&rest[..len]), &rest[len..]))
        } else {
            Some((Self::Char(ch), rest))
        }
    }
}

#[derive(Clone, Copy)]
enum Stop {
    Group,
    Degree,
    Fence,
    Cell,
}

impl Stop {
    fn before(self, token: Token<'_>) -> bool {
        match self {
            Self::Group => token == Token::Char('}'),
            Self::Degree => token == Token::Char(']'),
            Self::Fence => token == Token::Command("right"),
            Self::Cell => matches!(token, Token::Char('&') | Token::Command("\\" | "cr" | "end")),
        }
    }
}

#[derive(Clone, Copy)]
enum Columns<'a> {
    Centered,
    Aligned,
    Left,
    Specified(&'a str),
}

struct Parser<'a> {
    rest: &'a str,
    marks: Vec<Mark>,
    work: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<Token<'a>> {
        Token::read(self.rest).map(|(token, _)| token)
    }

    fn take(&mut self) -> Option<Token<'a>> {
        let (token, rest) = Token::read(self.rest)?;
        self.rest = rest;
        Some(token)
    }

    fn eat(&mut self, expected: Token<'_>) -> bool {
        if self.peek() != Some(expected) {
            return false;
        }
        self.take();
        true
    }

    fn charge(&mut self, cost: usize) -> Option<()> {
        self.work = self.work.checked_sub(cost)?;
        Some(())
    }

    fn frame(&mut self, depth: usize, cost: usize) -> Option<usize> {
        if depth == MAX_FRAMES {
            return None;
        }
        self.charge(cost)?;
        Some(depth + 1)
    }

    fn part(&self, start: usize, metrics: Metrics) -> Part {
        Part { marks: start..self.marks.len(), metrics, limits: false }
    }

    fn place(&mut self, part: &Part, x: f32, y: f32) {
        for mark in &mut self.marks[part.marks.clone()] {
            mark.x += x;
            mark.y += y;
        }
    }

    fn glyph(&mut self, text: &str, size: f32, variable: bool, pad: f32) -> Part {
        let start = self.marks.len();
        let above = size * 0.88;
        let width = text.chars().map(advance).sum::<f32>() * size + pad * 2.;
        self.marks.push(Mark { x: pad, y: -above, ink: Ink::Glyph { text: text.into(), size, variable } });
        self.part(start, Metrics { width, above, below: glyph_height(size) - above })
    }

    fn symbol(&mut self, ch: char, style: Style, variable: bool, pad: f32) -> Part {
        self.glyph(ch.encode_utf8(&mut [0; 4]), style.size, variable, style.size * pad)
    }

    fn rule(&mut self, x: f32, y: f32, width: f32, height: f32) {
        self.marks.push(Mark { x, y, ink: Ink::Rule { width, height } });
    }

    fn row(&mut self, style: Style, depth: usize, stop: Stop) -> Option<Part> {
        let start = self.marks.len();
        let mut metrics = Metrics::default();
        while self.peek().is_some_and(|token| !stop.before(token)) {
            let atom = self.atom(style, depth)?;
            let atom = self.scripts(atom, style, depth)?;
            self.place(&atom, metrics.width, 0.);
            metrics.width += atom.metrics.width;
            metrics.above = metrics.above.max(atom.metrics.above);
            metrics.below = metrics.below.max(atom.metrics.below);
        }
        Some(self.part(start, metrics))
    }

    fn atom(&mut self, style: Style, depth: usize) -> Option<Part> {
        let token = self.take()?;
        match token {
            Token::Char('{') => {
                let depth = self.frame(depth, 1)?;
                let part = self.row(style, depth, Stop::Group)?;
                self.eat(Token::Char('}')).then_some(part)
            }
            Token::Command(name) => self.command(name, style, depth),
            Token::Char(ch) => {
                let (ch, variable, pad) = match ch {
                    '-' => ('−', false, 0.13),
                    '+' | '*' | '±' | '×' | '·' | '÷' => (ch, false, 0.13),
                    '=' | '<' | '>' | '≈' | '≠' | '≤' | '≥' => (ch, false, 0.20),
                    '\'' => ('′', false, 0.),
                    ch if ch.is_alphabetic() => (ch, style.variables, 0.),
                    ch if ch.is_numeric() || "()[]|!?:;,./".contains(ch)
                        || matches!(ch, '←'..='⇿' | '∀'..='⋿') => (ch, false, 0.),
                    _ => return None,
                };
                self.charge(1)?;
                Some(self.symbol(ch, style, variable, pad))
            }
        }
    }

    fn command(&mut self, name: &str, style: Style, depth: usize) -> Option<Part> {
        let start = self.marks.len();
        let part = match name {
            "frac" | "dfrac" | "tfrac" | "binom" => {
                let depth = self.frame(depth, 1)?;
                let child = style.smaller(if name == "dfrac" || (name != "tfrac" && style.display) { 1. } else { 0.82 });
                let numerator = self.atom(child, depth)?;
                let denominator = self.atom(child, depth)?;
                let binomial = name == "binom";
                let stack = self.fraction(numerator, denominator, style.size, !binomial);
                if binomial { self.fenced(stack, Some('('), Some(')'), style) } else { stack }
            }
            "sqrt" => {
                let depth = self.frame(depth, 8)?;
                let degree = if self.eat(Token::Char('[')) {
                    let inner = self.frame(depth, 1)?;
                    let degree = self.row(style.smaller(0.56), inner, Stop::Degree)?;
                    if !self.eat(Token::Char(']')) || degree.marks.is_empty() {
                        return None;
                    }
                    Some(degree)
                } else {
                    None
                };
                let radicand = self.atom(style, depth)?;
                self.radical(radicand, degree, style)
            }
            "left" => {
                let depth = self.frame(depth, 1)?;
                let open = self.delimiter()?;
                let inner = self.row(style, depth, Stop::Fence)?;
                if !self.eat(Token::Command("right")) {
                    return None;
                }
                let close = self.delimiter()?;
                self.fenced(inner, open, close, style)
            }
            "begin" => {
                let depth = self.frame(depth, 1)?;
                self.environment(style, depth)?
            }
            "mathrm" => {
                let depth = self.frame(depth, 1)?;
                self.atom(Style { variables: false, ..style }, depth)?
            }
            "text" | "operatorname" => {
                self.charge(1)?;
                let text = self.metadata()?;
                if text.chars().any(char::is_control) {
                    return None;
                }
                self.glyph(text, style.size, false, if name == "operatorname" { style.size * 0.13 } else { 0. })
            }
            "," | ":" | ";" | " " | "quad" | "qquad" => {
                self.charge(1)?;
                let em = match name {
                    "," => 0.16,
                    ":" => 0.22,
                    ";" | " " => 0.3,
                    "quad" => 1.,
                    _ => 2.,
                };
                self.part(start, Metrics { width: em * style.size, ..Metrics::default() })
            }
            _ => {
                self.charge(1)?;
                let (text, class) = named_symbol(name)?;
                let (scale, pad) = match class {
                    Class::Variable | Class::Ordinary => (1., 0.),
                    Class::Binary => (1., 0.13),
                    Class::Relation => (1., 0.20),
                    Class::Large | Class::Limits => (if style.display { 1.35 } else { 1. }, 0.09),
                    Class::Function => (1., 0.09),
                };
                let variable = class == Class::Variable && style.variables;
                let mut part = self.glyph(text, style.size * scale, variable, style.size * pad);
                part.limits = class == Class::Limits && style.display;
                part
            }
        };
        Some(part)
    }

    fn scripts(&mut self, base: Part, style: Style, depth: usize) -> Option<Part> {
        let mut above = None;
        let mut below = None;
        while let Some(Token::Char(marker @ ('^' | '_'))) = self.peek() {
            let script = if marker == '^' { &mut above } else { &mut below };
            if script.is_some() {
                return None;
            }
            self.take();
            let depth = self.frame(depth, 1)?;
            *script = Some(self.atom(style.smaller(0.69), depth)?);
        }
        if above.is_none() && below.is_none() {
            return Some(base);
        }
        let Metrics { width, above: ascent, below: descent } = base.metrics;
        let sup = above.as_ref().map_or(Metrics::default(), |part| part.metrics);
        let sub = below.as_ref().map_or(Metrics::default(), |part| part.metrics);
        let side_gap = style.size * 0.05;
        let gap = style.size * 0.12;
        let mut superscript_y = -(style.size * 0.48).max(ascent * 0.72 + sup.below);
        let mut subscript_y = (style.size * 0.23).max(descent * 0.5 + sub.above * 0.55);
        let total_width = if base.limits {
            self.place(&base, (width.max(sup.width).max(sub.width) - width) / 2., 0.);
            superscript_y = -ascent - gap - sup.below;
            subscript_y = descent + gap + sub.above;
            width.max(sup.width).max(sub.width)
        } else {
            if above.is_some() && below.is_some() {
                let overlap = (superscript_y + sup.below + gap - subscript_y + sub.above).max(0.) / 2.;
                superscript_y -= overlap;
                subscript_y += overlap;
            }
            width + side_gap + sup.width.max(sub.width)
        };
        let mut metrics = Metrics { width: total_width, above: ascent, below: descent };
        if let Some(part) = above {
            let x = if base.limits { (total_width - sup.width) / 2. } else { width + side_gap };
            self.place(&part, x, superscript_y);
            metrics.above = ascent.max(sup.above - superscript_y);
        }
        if let Some(part) = below {
            let x = if base.limits { (total_width - sub.width) / 2. } else { width + side_gap };
            self.place(&part, x, subscript_y);
            metrics.below = descent.max(sub.below + subscript_y);
        }
        Some(self.part(base.marks.start, metrics))
    }

    fn fraction(&mut self, numerator: Part, denominator: Part, size: f32, bar: bool) -> Part {
        let axis = -size * 0.24;
        let gap = size * 0.14;
        let stroke = if bar { (size * 0.055).max(1.) } else { 0. };
        let width = numerator.metrics.width.max(denominator.metrics.width) + 2. * gap;
        let top = axis - gap - numerator.metrics.below;
        let bottom = axis + stroke + gap + denominator.metrics.above;
        self.place(&numerator, (width - numerator.metrics.width) / 2., top);
        self.place(&denominator, (width - denominator.metrics.width) / 2., bottom);
        if bar {
            self.rule(0., axis, width, stroke);
        }
        self.part(numerator.marks.start, Metrics {
            width,
            above: numerator.metrics.above - top,
            below: denominator.metrics.below + bottom,
        })
    }

    fn radical(&mut self, body: Part, degree: Option<Part>, style: Style) -> Part {
        let em = style.size;
        let top = -body.metrics.above - em * 0.14;
        let bottom = body.metrics.below;
        let size = ((bottom - top) / 0.95).max(em);
        let root = self.symbol('√', Style { size, ..style }, false, 0.);
        let root_y = bottom - root.metrics.below;
        let mut metrics = Metrics { width: 0., above: (root.metrics.above - root_y).max(-top), below: bottom };
        let mut start = body.marks.start;
        let mut x = 0.;
        if let Some(degree) = degree {
            start = degree.marks.start;
            x = degree.metrics.width - (root.metrics.width * 0.25).min(degree.metrics.width * 0.3);
            let y = top + em * 0.37;
            self.place(&degree, 0., y);
            metrics.above = metrics.above.max(degree.metrics.above - y);
        }
        self.place(&root, x, root_y);
        x += root.metrics.width * 0.85;
        self.place(&body, x + em * 0.05, 0.);
        self.rule(x, top, body.metrics.width + em * 0.15, (em * 0.055).max(1.));
        metrics.width = x + body.metrics.width + em * 0.15;
        self.part(start, metrics)
    }

    fn delimiter(&mut self) -> Option<Option<char>> {
        Some(match self.take()? {
            Token::Char('.') => None,
            Token::Char(ch @ ('(' | ')' | '[' | ']' | '|' | '/' | '<' | '>')) => {
                Some(match ch { '<' => '⟨', '>' => '⟩', _ => ch })
            }
            Token::Command("{" | "lbrace") => Some('{'),
            Token::Command("}" | "rbrace") => Some('}'),
            Token::Command("langle") => Some('⟨'),
            Token::Command("rangle") => Some('⟩'),
            Token::Command("vert" | "lvert" | "rvert") => Some('|'),
            Token::Command("|" | "Vert" | "lVert" | "rVert") => Some('‖'),
            _ => return None,
        })
    }

    fn fenced(&mut self, body: Part, left: Option<char>, right: Option<char>, style: Style) -> Part {
        let height = body.metrics.above + body.metrics.below;
        let size = (height / 0.97).max(style.size);
        let style = Style { size, ..style };
        let middle = (body.metrics.below - body.metrics.above) / 2.;
        let mut metrics = body.metrics;
        for (delimiter, left) in [(left, true), (right, false)] {
            if let Some(ch) = delimiter {
                let mark = self.symbol(ch, style, false, 0.);
                let y = middle + (mark.metrics.above - mark.metrics.below) / 2.;
                if left {
                    self.place(&body, mark.metrics.width, 0.);
                }
                self.place(&mark, if left { 0. } else { metrics.width }, y);
                metrics.width += mark.metrics.width;
                metrics.above = metrics.above.max(mark.metrics.above - y);
                metrics.below = metrics.below.max(mark.metrics.below + y);
            }
        }
        self.part(body.marks.start, metrics)
    }

    fn metadata(&mut self) -> Option<&'a str> {
        let text = self.rest.trim_start_matches(char::is_whitespace).strip_prefix('{')?;
        let end = text.find(['}', '{', '\\'])?;
        if text.as_bytes()[end] != b'}' || end == 0 {
            return None;
        }
        self.rest = &text[end + 1..];
        Some(&text[..end])
    }

    fn environment(&mut self, style: Style, depth: usize) -> Option<Part> {
        let name = self.metadata()?;
        let (left, right, columns) = match name {
            "matrix" | "smallmatrix" | "gathered" | "gather" | "gather*" => (None, None, Columns::Centered),
            "pmatrix" => (Some('('), Some(')'), Columns::Centered),
            "bmatrix" => (Some('['), Some(']'), Columns::Centered),
            "Bmatrix" => (Some('{'), Some('}'), Columns::Centered),
            "vmatrix" => (Some('|'), Some('|'), Columns::Centered),
            "Vmatrix" => (Some('‖'), Some('‖'), Columns::Centered),
            "align" | "align*" | "aligned" | "split" => (None, None, Columns::Aligned),
            "cases" => (Some('{'), None, Columns::Left),
            "array" => {
                let spec = self.metadata()?;
                if !spec.bytes().all(|b| matches!(b, b'l' | b'c' | b'r')) || spec.len() > MAX_WORK {
                    return None;
                }
                (None, None, Columns::Specified(spec))
            }
            _ => return None,
        };
        let style = if name == "smallmatrix" { style.smaller(0.75) } else { style };
        let first = self.row(style, depth, Stop::Cell)?;
        let table = self.table(style, depth, first, columns, Some(name))?;
        Some(self.fenced(table, left, right, style))
    }

    fn table(&mut self, style: Style, depth: usize, first: Part, columns: Columns<'_>, end: Option<&str>) -> Option<Part> {
        let start = first.marks.start;
        let mut cells = vec![first];
        let mut rows = Vec::new();
        let mut first_cell = 0;
        loop {
            match self.take() {
                Some(Token::Char('&')) => {}
                Some(Token::Command("\\" | "cr")) => {
                    rows.push(first_cell..cells.len());
                    first_cell = cells.len();
                    if self.peek().is_none() || self.peek() == Some(Token::Command("end")) {
                        continue;
                    }
                }
                Some(Token::Command("end")) if end.is_some() => {
                    if self.metadata()? != end? {
                        return None;
                    }
                    break;
                }
                None if end.is_none() => break,
                _ => return None,
            }
            self.charge(1)?;
            cells.push(self.row(style, depth, Stop::Cell)?);
        }
        if first_cell < cells.len() {
            rows.push(first_cell..cells.len());
        }
        if self.marks.len() == start {
            return None;
        }
        let count = rows.iter().map(Range::len).max()?;
        let count = match columns {
            Columns::Specified(spec) if count > spec.len() => return None,
            Columns::Specified(spec) => spec.len(),
            _ => count,
        };
        let em = style.size;
        let mut widths = vec![0_f32; count];
        let mut heights = Vec::with_capacity(rows.len());
        let mut height = 0.;
        let gap = em * 0.23;
        for row in &rows {
            let mut above = em * 0.62;
            let mut below = em * 0.19;
            for (col, part) in cells[row.clone()].iter().enumerate() {
                widths[col] = widths[col].max(part.metrics.width);
                above = above.max(part.metrics.above);
                below = below.max(part.metrics.below);
            }
            heights.push((above, below));
            height += above + below;
        }
        height += gap * (rows.len() - 1) as f32;
        let above = height / 2. + em * 0.24;
        let mut y = -above;
        let offsets: Vec<_> = widths.iter().enumerate().scan(0., |x, (col, w)| {
            let at = *x;
            let separation = if col + 1 == count { 0. } else if matches!(columns, Columns::Aligned) && col % 2 == 0 { 0.18 } else { 0.8 };
            *x += w + em * separation;
            Some(at)
        }).collect();
        for (row, (row_above, row_below)) in rows.into_iter().zip(heights) {
            for (col, part) in cells[row].iter().enumerate() {
                let alignment = match columns {
                    Columns::Aligned if col % 2 == 0 => b'r',
                    Columns::Aligned | Columns::Left => b'l',
                    Columns::Centered => b'c',
                    Columns::Specified(spec) => spec.as_bytes()[col],
                };
                let space = widths[col] - part.metrics.width;
                let dx = match alignment { b'r' => space, b'c' => space / 2., _ => 0. };
                self.place(part, offsets[col] + dx, y + row_above);
            }
            y += row_above + row_below + gap;
        }
        Some(self.part(start, Metrics { width: offsets[count - 1] + widths[count - 1], above, below: height - above }))
    }
}

fn glyph_height(size: f32) -> f32 {
    size * 1.2
}

/// The advances of DejaVu Serif from the space to the tilde, in thousandths. Those of Times are less.
const ADVANCES: [u16; 95] = [
    318, 402, 460, 838, 636, 950, 890, 275, 390, 390, 500, 838, 318, 338, 318, 337, 636, 636, 636, 636, 636, 636, 636, 636, 636,
    636, 337, 337, 838, 838, 838, 536, 1000, 722, 735, 765, 802, 730, 694, 799, 872, 395, 401, 747, 664, 1024, 875, 820, 673, 820,
    753, 685, 667, 843, 722, 1028, 712, 660, 695, 390, 337, 390, 838, 500, 500, 596, 640, 560, 640, 592, 370, 640, 644, 320, 310,
    606, 320, 948, 644, 602, 640, 640, 478, 513, 402, 644, 565, 856, 564, 565, 527, 636, 337, 636, 838,
];

// Fonts are GPUI's, and this runs where it is not: the advances of the other characters have some room.
fn advance(ch: char) -> f32 {
    if let Some(&width) = (ch as usize).checked_sub(32).and_then(|at| ADVANCES.get(at)) {
        return f32::from(width) / 1000.;
    }
    match ch {
        '′' => 0.39,
        '⟨' | '⟩' => 0.49,
        '…' | '⋯' => 1.01,
        '∑' => 0.72,
        '−' => 0.84,
        '∀'..='⋿' | '←'..='⇿' => 0.89,
        c if c.is_alphabetic() && c.len_utf8() >= 3 => 1.05,
        _ => 0.79,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Ordinary,
    Variable,
    Function,
    Binary,
    Relation,
    Large,
    Limits,
}

fn named_symbol(name: &str) -> Option<(&str, Class)> {
    use Class::*;
    Some(match name {
        "alpha" => ("α", Variable), "beta" => ("β", Variable), "gamma" => ("γ", Variable),
        "delta" => ("δ", Variable), "epsilon" => ("ϵ", Variable), "varepsilon" => ("ε", Variable),
        "zeta" => ("ζ", Variable), "eta" => ("η", Variable), "theta" => ("θ", Variable),
        "vartheta" => ("ϑ", Variable), "iota" => ("ι", Variable), "kappa" => ("κ", Variable),
        "varkappa" => ("ϰ", Variable), "lambda" => ("λ", Variable), "mu" => ("μ", Variable),
        "nu" => ("ν", Variable), "xi" => ("ξ", Variable), "omicron" => ("ο", Variable),
        "pi" => ("π", Variable), "varpi" => ("ϖ", Variable), "rho" => ("ρ", Variable),
        "varrho" => ("ϱ", Variable), "sigma" => ("σ", Variable), "varsigma" => ("ς", Variable),
        "tau" => ("τ", Variable), "upsilon" => ("υ", Variable), "phi" => ("ϕ", Variable),
        "varphi" => ("φ", Variable), "chi" => ("χ", Variable), "psi" => ("ψ", Variable),
        "omega" => ("ω", Variable),
        "Gamma" => ("Γ", Ordinary), "Delta" => ("Δ", Ordinary), "Theta" => ("Θ", Ordinary),
        "Lambda" => ("Λ", Ordinary), "Xi" => ("Ξ", Ordinary), "Pi" => ("Π", Ordinary),
        "Sigma" => ("Σ", Ordinary), "Upsilon" => ("Υ", Ordinary), "Phi" => ("Φ", Ordinary),
        "Psi" => ("Ψ", Ordinary), "Omega" => ("Ω", Ordinary),
        "sum" => ("∑", Limits), "prod" => ("∏", Limits), "coprod" => ("∐", Limits),
        "bigcup" => ("⋃", Limits), "bigcap" => ("⋂", Limits), "lim" => ("lim", Limits),
        "int" => ("∫", Large), "iint" => ("∬", Large), "iiint" => ("∭", Large),
        "oint" => ("∮", Large),
        "sin" | "cos" | "tan" | "sinh" | "cosh" | "tanh" | "log" | "ln" | "exp" | "min" | "max" | "det" => (name, Function),
        "pm" => ("±", Binary), "mp" => ("∓", Binary), "times" => ("×", Binary),
        "div" => ("÷", Binary), "cdot" => ("·", Binary), "ast" => ("∗", Binary),
        "oplus" => ("⊕", Binary), "otimes" => ("⊗", Binary), "cup" => ("∪", Binary),
        "cap" => ("∩", Binary), "land" | "wedge" => ("∧", Binary), "lor" | "vee" => ("∨", Binary),
        "setminus" => ("∖", Binary),
        "le" | "leq" => ("≤", Relation), "ge" | "geq" => ("≥", Relation),
        "ne" | "neq" => ("≠", Relation), "approx" => ("≈", Relation), "equiv" => ("≡", Relation),
        "sim" => ("∼", Relation), "simeq" => ("≃", Relation), "cong" => ("≅", Relation),
        "propto" => ("∝", Relation), "in" => ("∈", Relation), "notin" => ("∉", Relation),
        "ni" => ("∋", Relation), "subset" => ("⊂", Relation), "subseteq" => ("⊆", Relation),
        "supset" => ("⊃", Relation), "supseteq" => ("⊇", Relation),
        "to" | "rightarrow" => ("→", Relation), "gets" | "leftarrow" => ("←", Relation),
        "leftrightarrow" => ("↔", Relation), "Rightarrow" | "implies" => ("⇒", Relation),
        "Leftarrow" => ("⇐", Relation), "Leftrightarrow" | "iff" => ("⇔", Relation),
        "mapsto" => ("↦", Relation),
        "infty" => ("∞", Ordinary), "partial" => ("∂", Ordinary), "nabla" => ("∇", Ordinary),
        "forall" => ("∀", Ordinary), "exists" => ("∃", Ordinary), "neg" | "lnot" => ("¬", Ordinary),
        "emptyset" | "varnothing" => ("∅", Ordinary), "ell" => ("ℓ", Ordinary), "hbar" => ("ℏ", Ordinary),
        "dots" | "ldots" => ("…", Ordinary), "cdots" => ("⋯", Ordinary), "vdots" => ("⋮", Ordinary),
        "ddots" => ("⋱", Ordinary), "prime" => ("′", Ordinary),
        "{" | "lbrace" => ("{", Ordinary), "}" | "rbrace" => ("}", Ordinary),
        "langle" => ("⟨", Ordinary), "rangle" => ("⟩", Ordinary),
        "vert" => ("|", Ordinary), "|" | "Vert" => ("‖", Ordinary),
        "_" => ("_", Ordinary), "&" => ("&", Ordinary), "#" => ("#", Ordinary),
        "%" => ("%", Ordinary), "$" => ("$", Ordinary),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recognized(text: &str) -> Vec<(&str, &str, bool)> {
        spans(text).into_iter().map(|span| (&text[span.range], span.latex, span.display)).collect()
    }

    #[test]
    fn prose_keeps_currency_unclosed_tokens_and_non_ascii_offsets() {
        assert_eq!(recognized("π costs $5 and $10. It grows as $x+1$, not $ y$ or $z."), [
            ("$x+1$", "x+1", false),
        ]);
        assert!(spans("$12.50-$19.99 or $5$９ or $$$x$$$").is_empty());
        assert_eq!(recognized("$$ orphan, $x$ and $ends, then $y$"), [
            ("$x$", "x", false), ("$y$", "y", false),
        ]);
    }

    #[test]
    fn display_recognizes_lines_and_escaped_dollars_but_not_code() {
        let latex = "\\begin{matrix}\n1 & 2 \\\\\n3 & 4\n\\end{matrix}";
        let raw = format!("$$\n{latex}\n$$");
        assert_eq!(recognized(&raw), [(raw.as_str(), latex, true)]);
        assert!(spans("$x\ny$").is_empty());
        let raw = r"$$x \$ y$$";
        assert_eq!(recognized(raw), [(raw, r"x \$ y", true)]);
        glyph(&Formula::parse(r"x \$ y", true).unwrap(), "$");
        assert!(spans("$$x `literal` y$$").is_empty());
    }

    #[test]
    fn escaped_dollars_do_not_close_inline_math_and_prose_decoding_respects_slash_parity() {
        assert_eq!(recognized(r"\$x\$ \\$y$ $a\$b$ \\\$10"),
            [("$y$", "y", false), (r"$a\$b$", r"a\$b", false)]);
        glyph(&Formula::parse(r"a\$b", false).unwrap(), "$");
        assert_eq!(literal_dollars(r"\$x\$ and \\\$10", |_| {}), r"$x$ and \\$10");
        assert!(matches!(literal_dollars(r"\\$10", |_| {}), Cow::Borrowed(_)));
    }

    #[test]
    fn code_uses_exact_backtick_runs_and_can_cross_lines() {
        let raw = "``a `$x$`\n\\$5 \\``; math $π$, `more $x$`, and $q `code` r$.";
        assert_eq!(recognized(raw), [("$π$", "π", false)]);
        assert_eq!(literal_dollars(raw, |_| {}), raw);
        assert_eq!(recognized(r"\` $x$ ``code $y$`` and `` orphan $z$"), [
            ("$x$", "x", false), ("$z$", "z", false),
        ]);
        assert_eq!(recognized(r"\``$code$` and $x$"), [("$x$", "x", false)]);
        assert_eq!(literal_dollars(r"`\$5` and \$10", |_| {}), r"`\$5` and $10");
    }

    fn glyph(formula: &Formula, expected: &str) -> (f32, f32) {
        formula.marks.iter().find_map(|mark| match &mark.ink {
            Ink::Glyph { text, .. } if &text[..] == expected => Some((mark.x, mark.y)),
            _ => None,
        }).unwrap()
    }

    #[test]
    fn typesets_greek_and_scripts_and_expands_the_reserved_box() {
        let base = Formula::parse("x", false).unwrap();
        let scripted = Formula::parse(r"x_i^{\pi}", false).unwrap();
        let (x, baseline) = glyph(&scripted, "x");
        let (sub, lower) = glyph(&scripted, "i");
        let (sup, upper) = glyph(&scripted, "π");
        assert!(sub > x && sup > x && upper < baseline && lower > baseline);
        assert!(scripted.width() > base.width() && scripted.height() > base.height());
        let sum = Formula::parse(r"\sum_{k=1}^n k=\frac{n(n+1)}{2}", true).unwrap();
        let (op_x, op_y) = glyph(&sum, "∑");
        let (upper_x, upper_y) = glyph(&sum, "n");
        let (_, lower_y) = glyph(&sum, "=");
        assert!(upper_y < op_y && lower_y > op_y && (upper_x - op_x).abs() < 15.);
    }

    #[test]
    fn stacks_fractions_and_places_a_radical_over_its_radicand() {
        let formula = Formula::parse(r"\frac{a}{\sqrt[3]{b}}", true).unwrap();
        let (_, numerator) = glyph(&formula, "a");
        let (root_x, _) = glyph(&formula, "√");
        let (body_x, denominator) = glyph(&formula, "b");
        let (degree_x, degree_y) = glyph(&formula, "3");
        let mut rules = formula.marks.iter().filter(|mark| matches!(mark.ink, Ink::Rule { .. }));
        let roof = rules.next().unwrap();
        let bar = rules.next().unwrap();
        assert!(numerator < bar.y && bar.y < roof.y && roof.y < denominator);
        assert!(degree_x < root_x && root_x < body_x && degree_y < denominator);
        assert!(formula.height() > 30.);
    }

    #[test]
    fn aligns_matrix_columns_and_equations_and_stretches_delimiters() {
        // Letters of one width, as each is centered in its column.
        let matrix = Formula::parse(r"\begin{bmatrix}b & d\\p & q\end{bmatrix}", true).unwrap();
        let [a, b, c, d] = ["b", "d", "p", "q"].map(|letter| glyph(&matrix, letter));
        let left = glyph(&matrix, "[");
        let right = glyph(&matrix, "]");
        assert_eq!((a.0, b.0), (c.0, d.0));
        assert_eq!((a.1, c.1), (b.1, d.1));
        assert!(left.0 < a.0 && a.0 < b.0 && b.0 < right.0 && a.1 < c.1);
        assert!(matrix.height() > Formula::parse("[a]", true).unwrap().height());
        let aligned = Formula::parse(r"\begin{aligned}x &= a\\uvw &= b\end{aligned}", true).unwrap();
        let a = glyph(&aligned, "a");
        let b = glyph(&aligned, "b");
        assert_eq!(a.0, b.0);
        assert!(a.1 < b.1);
    }

    #[test]
    fn malformed_or_unsupported_tex_leaves_the_formulas_whole_for_fallback() {
        for latex in [r"\wat{x}", r"\frac{x}", r"\sqrt[3{x}", r"x^2^3", r"^2", r"x_", r"\left(x", r"\begin{matrix}a\end{aligned}", r"\href{https://example.com}{x}"] {
            let raw = format!("start ${latex}$ end");
            assert_eq!(recognized(&raw), [(&raw[6..raw.len() - 4], latex, false)]);
            assert!(Formula::parse(latex, false).is_none(), "{latex}");
        }
    }

    #[test]
    fn enforces_source_size_structure_depth_and_work_separately() {
        assert!(Formula::parse(&format!("x{}", " ".repeat(2047)), false).is_some());
        assert!(Formula::parse(&format!("x{}", " ".repeat(2048)), false).is_none());
        assert!(Formula::parse(&format!("\\text{{{}}}", "[".repeat(254)), false).is_some());
        assert!(Formula::parse(&format!("\\text{{{}}}", "[".repeat(255)), false).is_none());
        assert!(Formula::parse(&format!("{}x{}", "{".repeat(16), "}".repeat(16)), false).is_some());
        assert!(Formula::parse(&format!("{}x{}", "{".repeat(17), "}".repeat(17)), false).is_none());
        assert!(Formula::parse(&"x".repeat(128), false).is_some());
        assert!(Formula::parse(&"x".repeat(129), false).is_none());
        assert!(Formula::parse(&r"\sqrt x".repeat(14), true).is_some());
        assert!(Formula::parse(&r"\sqrt x".repeat(15), true).is_none());
    }
}
