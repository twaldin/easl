use super::vt::{Look, Modes, mark};
use std::{ops::Range, sync::Arc};
use vt100::{Cell, MouseProtocolEncoding, MouseProtocolMode, Screen};

pub(crate) type CellPoint = (u16, u16);

pub(super) fn row_text<'a>(cells: impl IntoIterator<Item = &'a Cell>) -> String {
    let mut text = String::new();
    for cell in cells.into_iter().filter(|cell| !cell.is_wide_continuation()) {
        text.push_str(if cell.has_contents() { cell.contents() } else { " " });
    }
    text.truncate(text.trim_end().len());
    text
}

/// A published viewport copies only visible cells, not the parser's scrollback buffer.
pub(crate) struct VisibleScreen {
    rows: Vec<Row>,
    cols: u16,
    /// The looks of the cells that have one, by their numbers.
    looks: Vec<(u16, Look)>,
    pub(crate) cursor: Option<CellPoint>,
    /// Where text goes, also while the cursor is hidden. None in the history.
    pub(crate) place: Option<CellPoint>,
    pub(crate) modes: Modes,
    pub(crate) bracketed_paste: bool,
    pub(crate) mouse_mode: MouseProtocolMode,
    pub(crate) mouse_encoding: MouseProtocolEncoding,
}

#[derive(PartialEq)]
struct Row {
    cells: Vec<Cell>,
    wrapped: bool,
}

impl VisibleScreen {
    /// The screen of a `vt100` parser of its own.
    #[cfg(test)]
    pub(crate) fn new(screen: &Screen) -> Self {
        Self::read(screen, Modes::default(), &[])
    }

    pub(crate) fn blank(rows: u16, cols: u16) -> Self {
        Self::read(vt100::Parser::new(rows, cols, 0).screen(), Modes::default(), &[])
    }

    /// `screen` as it shows now. `looks` are all that its terminal has numbered.
    pub(super) fn read(screen: &Screen, modes: Modes, looks: &[Look]) -> Self {
        let (rows, cols) = screen.size();
        let mut marks = Vec::new();
        let rows = (0..rows).map(|row| Row {
            cells: (0..cols).map_while(|col| screen.cell(row, col).inspect(|cell| {
                if let Some(mark) = mark(cell) && marks.last() != Some(&mark) {
                    marks.push(mark);
                }
            }).cloned()).collect(),
            wrapped: screen.row_wrapped(row),
        }).collect();
        let place = (screen.scrollback() == 0).then(|| {
            let (row, col) = screen.cursor_position();
            (row, col.min(cols - 1))
        });
        marks.sort_unstable();
        marks.dedup();
        Self {
            rows,
            cols,
            looks: marks.into_iter()
                .filter_map(|mark| Some((mark, looks.get(usize::from(mark))?.clone()))).collect(),
            cursor: place.filter(|_| !screen.hide_cursor()),
            place,
            modes,
            bracketed_paste: screen.bracketed_paste(),
            mouse_mode: screen.mouse_protocol_mode(),
            mouse_encoding: screen.mouse_protocol_encoding(),
        }
    }

    pub(crate) fn size(&self) -> CellPoint {
        (self.rows.len() as u16, self.cols)
    }

    /// The text of the row where text goes. None in the history.
    pub(crate) fn typing_row(&self) -> Option<String> {
        self.place.map(|(row, _)| row_text(&self.rows[usize::from(row)].cells))
    }

    pub(crate) fn cell(&self, row: u16, col: u16) -> Option<&Cell> {
        self.rows.get(usize::from(row))?.cells.get(usize::from(col))
    }

    /// What `cell` looks like beyond what it can say, if anything.
    pub(crate) fn look(&self, cell: &Cell) -> Option<&Look> {
        let mark = mark(cell)?;
        let at = self.looks.binary_search_by_key(&mark, |(mark, _)| *mark).ok()?;
        Some(&self.looks[at].1)
    }

    /// The address that a program gave the text at `at`.
    pub(crate) fn link(&self, (row, col): CellPoint) -> Option<&Arc<str>> {
        let cell = self.cell(row, self.glyph((row, col)).start.1).filter(|cell| cell.has_contents())?;
        self.look(cell)?.link.as_ref()
    }

    /// Whether row `row` shows the same as row `then` of `before`, an earlier screen of the same terminal.
    pub(crate) fn same_row(&self, row: u16, before: &Self, then: u16) -> bool {
        self.rows[usize::from(row)].cells == before.rows[usize::from(then)].cells
    }

    fn glyph(&self, (row, col): CellPoint) -> Range<CellPoint> {
        let start = if self.cell(row, col).is_some_and(Cell::is_wide_continuation) {
            col.saturating_sub(1)
        } else {
            col
        };
        let width = if self.cell(row, start).is_some_and(Cell::is_wide) { 2 } else { 1 };
        (row, start)..(row, (start + width).min(self.cols))
    }

    fn logical_line(&self, (row, _): CellPoint) -> Range<CellPoint> {
        let (mut first, mut last) = (row, row);
        while first > 0 && self.rows[usize::from(first - 1)].wrapped {
            first -= 1;
        }
        while last + 1 < self.size().0 && self.rows[usize::from(last)].wrapped {
            last += 1;
        }
        (first, 0)..(last, self.cols)
    }

    fn word(&self, hit: CellPoint) -> Range<CellPoint> {
        let class = |(row, col)| match self.cell(row, col).and_then(|cell| cell.contents().chars().next()) {
            None => 0,
            Some(ch) if ch.is_whitespace() => 0,
            Some(ch) if ch.is_alphanumeric() || ch == '_' => 1,
            Some(_) => 2,
        };
        let line = self.logical_line(hit);
        let mut word = self.glyph(hit);
        let kind = class(word.start);
        while word.start > line.start {
            let (row, col) = word.start;
            let prev = self.glyph(if col == 0 { (row - 1, self.cols - 1) } else { (row, col - 1) });
            if class(prev.start) != kind { break; }
            word.start = prev.start;
        }
        while word.end < line.end {
            let (row, col) = word.end;
            let next = self.glyph(if col == self.cols { (row + 1, 0) } else { (row, col) });
            if class(next.start) != kind { break; }
            word.end = next.end;
        }
        word
    }

    /// Logical row text and the byte under the pointer, skipping wide glyph continuation cells.
    pub(crate) fn line_at(&self, hit: CellPoint) -> Option<(String, usize)> {
        let hit = self.glyph(hit).start;
        self.cell(hit.0, hit.1).filter(|cell| cell.has_contents())?;
        let line = self.logical_line(hit);
        let mut text = String::new();
        let mut byte = 0;
        for row in line.start.0..=line.end.0 {
            for col in 0..self.cols {
                if (row, col) == hit {
                    byte = text.len();
                }
                self.append_cell(&mut text, row, col);
            }
        }
        Some((text, byte))
    }

    fn append_cell(&self, text: &mut String, row: u16, col: u16) {
        match self.cell(row, col) {
            Some(cell) if cell.is_wide_continuation() => (),
            Some(cell) if cell.has_contents() => text.push_str(cell.contents()),
            _ => text.push(' '),
        }
    }

    pub(crate) fn text(&self, row: u16) -> String {
        row_text((0..self.size().1).map_while(|col| self.cell(row, col)))
    }

    #[cfg(all(test, unix))]
    pub(crate) fn contents(&self) -> String {
        let range = TextRange((0, 0)..(self.size().0 - 1, self.cols));
        range.copy(self).trim_end_matches('\n').to_owned()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Unit {
    Cell,
    Word,
    Line,
}

impl Unit {
    pub(crate) fn from_clicks(clicks: usize) -> Self {
        match clicks {
            0 | 1 => Self::Cell,
            2 => Self::Word,
            _ => Self::Line,
        }
    }

    pub(crate) fn select(self, screen: &VisibleScreen, anchor: CellPoint, head: CellPoint) -> Option<TextRange> {
        let span = |point| match self {
            Self::Cell => screen.glyph(point),
            Self::Word => screen.word(point),
            Self::Line => screen.logical_line(point),
        };
        if matches!(self, Self::Cell) && screen.glyph(anchor) == screen.glyph(head) {
            return None;
        }
        let (anchor, head) = (span(anchor), span(head));
        Some(TextRange(anchor.start.min(head.start)..anchor.end.max(head.end)))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TextRange(Range<CellPoint>);

impl TextRange {
    pub(crate) fn rows(&self, cols: u16) -> impl Iterator<Item = (u16, Range<u16>)> + '_ {
        let (start, end) = (self.0.start, self.0.end);
        (start.0..=end.0).map(move |row| {
            let left = if row == start.0 { start.1 } else { 0 };
            let right = if row == end.0 { end.1 } else { cols };
            (row, left..right)
        })
    }

    pub(crate) fn copy(&self, screen: &VisibleScreen) -> String {
        let mut text = String::new();
        for (row, mut columns) in self.rows(screen.cols) {
            let data = &screen.rows[usize::from(row)];
            if !data.wrapped || row == self.0.end.0 {
                while columns.end > columns.start && !screen.cell(row, columns.end - 1)
                    .is_some_and(|cell| cell.has_contents() || cell.is_wide_continuation())
                {
                    columns.end -= 1;
                }
            }
            for col in columns {
                screen.append_cell(&mut text, row, col);
            }
            if row != self.0.end.0 && !data.wrapped {
                text.push('\n');
            }
        }
        text
    }

    pub(crate) fn remains(&self, before: &VisibleScreen, after: &VisibleScreen) -> bool {
        before.size() == after.size() && self.rows(before.cols).all(|(row, columns)| {
            before.rows[usize::from(row)].wrapped == after.rows[usize::from(row)].wrapped
                && columns.into_iter().all(|col| before.cell(row, col) == after.cell(row, col))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_a_reverse_drag_from_a_wide_cell_across_hard_and_soft_wraps() {
        let mut parser = vt100::Parser::new(4, 10, 0);
        parser.process("one 界!\r\nabcdefghijklmno".as_bytes());
        let screen = VisibleScreen::new(parser.screen());
        let range = Unit::Cell.select(&screen, (2, 2), (0, 5)).unwrap();
        assert_eq!(range.copy(&screen), "界!\nabcdefghijklm");
        assert_eq!(range.rows(10).collect::<Vec<_>>(), [(0, 4..10), (1, 0..10), (2, 0..3)]);
    }

    #[test]
    fn multi_click_and_link_byte_work_across_wrapped_cells() {
        let mut parser = vt100::Parser::new(4, 12, 0);
        parser.process("界 src/work.rs:42\r\nother".as_bytes());
        let screen = VisibleScreen::new(parser.screen());
        let (line, byte) = screen.line_at((1, 1)).unwrap();
        assert_eq!(&line[byte..byte + 1], "s");
        assert_eq!(line.trim_end(), "界 src/work.rs:42");
        assert_eq!(Unit::Word.select(&screen, (0, 8), (0, 8)).unwrap().copy(&screen), "work");
        assert_eq!(Unit::Line.select(&screen, (1, 2), (1, 2)).unwrap().copy(&screen), "界 src/work.rs:42");
    }

    #[test]
    fn double_click_selects_the_same_word_from_either_side_of_a_wrap() {
        let mut parser = vt100::Parser::new(3, 8, 0);
        parser.process(b"go longword next");
        let screen = VisibleScreen::new(parser.screen());
        for hit in [(0, 6), (1, 1)] {
            assert_eq!(Unit::Word.select(&screen, hit, hit).unwrap().copy(&screen), "longword");
        }
    }
}
