use super::{Keys, Tool, Viewer, ZoomText, icons, pixels};
use super::note_style::{self, Style, Widths};
use super::miniature::Pen;
use super::note_math::{self, Formula};
use super::note_mermaid::{self, Diagram, Failure};
use super::{content_links, file_open};
use crate::settings;
use crate::palette::{ACCENT, ADDED_SURFACE, BOARD, HAIRLINE, HIGHLIGHT, INK, MUTED, OUTLINE, PANEL, RAISED, REMOVED_SURFACE, TILE, is_gray, resolve, rgb};
use easl_desktop::{FenceLine, Frame, MERMAID, NoteExcerpt, NoteKind, NoteLines, note_lines};
use gpui::{
    ClickEvent, Context, Div, FontFeatures, FontWeight, HighlightStyle, KeyDownEvent, MouseButton, MouseDownEvent, Pixels,
    Point, Role, SharedString, Window, div, prelude::*, px, };
use std::{borrow::Cow, collections::HashMap, fmt::Write as _, iter::Peekable, ops::{Range, RangeInclusive}, sync::{Arc, LazyLock}};
use unicode_segmentation::UnicodeSegmentation;

#[path = "note_rich.rs"]
mod rich;
use rich::{Align, StyleRun};
#[path = "note_quote.rs"]
mod quote;
use quote::Quote;
pub(super) use rich::{BOLD, CODE, ITALIC, LINK, MARK, STRIKE, written};

const MAX_BYTES: usize = 64 * 1024;
const MAX_ROWS: usize = 1536;
const MAX_ROW_BYTES: usize = 1024;
const MAX_FENCES: usize = 20;
/// The letters of a line that was wrapped where it was written.
const WRAPPED: usize = 60;
/// The space after a table.
const TABLE_AFTER: u16 = 8;
/// Digits of one width, for numbers that are under each other.
static FIGURES: LazyLock<FontFeatures> = LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".into(), 1)])));

pub(super) type DiagramResult = Result<Arc<Diagram>, Failure>;

#[derive(Clone, Debug)]
pub(super) enum DiagramState {
    Source,
    /// Drawn for another width, and shown until it is drawn for this one.
    Old(DiagramResult),
    Shown(DiagramResult),
}

#[derive(Clone, Debug)]
struct InlineRun {
    at: Range<usize>,
    display: bool,
    art: InlineArt,
}

#[derive(Clone, Debug)]
enum InlineArt {
    Math(Option<Arc<Formula>>),
    Image(Arc<Picture>),
}

impl InlineArt {
    fn size(&self, room: u16) -> Option<[f32; 2]> {
        match self {
            Self::Math(Some(formula)) => {
                let scale = formula.scale_to(room);
                Some([formula.width() * scale, formula.line() * scale])
            }
            Self::Image(picture) => Some(picture.fitted(room)),
            Self::Math(None) => None,
        }
    }
}

#[derive(Debug)]
pub(super) struct Picture {
    pub(super) image: Arc<gpui::RenderImage>,
    pub(super) natural: [u32; 2],
    pub(super) stamp: String,
    pub(super) released: smol::channel::Sender<Arc<gpui::RenderImage>>,
}

impl Drop for Picture {
    fn drop(&mut self) {
        let _ = self.released.try_send(self.image.clone());
    }
}

impl Picture {
    fn fitted(&self, room: u16) -> [f32; 2] {
        let [w, h] = self.natural.map(|side| side as f32);
        let w_fit = w.min(f32::from(room.max(1)));
        [w_fit, (h * (w_fit / w)).round().max(1.)]
    }
}

pub(super) type Pictures = HashMap<SharedString, Arc<Picture>>;

#[derive(Clone, Debug)]
enum Fence {
    Diagram { source: Arc<str>, request: Result<usize, &'static str> },
    Quote(Quote),
}

#[derive(Clone, Debug)]
pub(super) struct Document {
    blocks: Box<[Block]>,
    truncated: bool,
    row_limit: usize,
}

#[derive(Clone, Debug)]
struct Block {
    /// Where in the Markdown its text starts.
    at: usize,
    text: Box<str>,
    links: Vec<InlineLink>,
    styles: Vec<StyleRun>,
    kind: NoteKind,
    quotes: u8,
    list_columns: u8,
    marker: Marker,
    math: Vec<InlineRun>,
    fence: Option<Fence>,
    table: Option<Box<TableRow>>,
    continues: bool,
}

#[derive(Clone, Debug)]
struct InlineLink {
    label: Range<usize>,
    target: Target,
}

#[derive(Clone, Debug)]
enum Target {
    Link(SharedString),
    Image(SharedString),
    Literal,
}

impl InlineLink {
    fn picture<'a>(&self, pictures: &'a Pictures) -> Option<&'a Arc<Picture>> {
        if let Target::Image(path) = &self.target { pictures.get(path) } else { None }
    }

    fn url(&self) -> Option<&SharedString> {
        match &self.target {
            Target::Link(url) => Some(url),
            Target::Image(path) if file_open::media_link(path) => Some(path),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct TableRow {
    cells: Box<[Block]>,
    aligns: Arc<[Align]>,
    header: bool,
}

#[derive(Clone, Copy)]
struct SourceLine<'a> {
    text: &'a str,
    spaces: usize,
    limit: usize,
}

// An ordered marker contains at most nine ASCII digits and a delimiter.
#[derive(Clone, Copy, Default, Debug)]
struct Marker {
    bytes: [u8; 10],
    len: u8,
    task: Option<bool>,
}

impl Marker {
    fn new(raw: Option<&str>) -> Self {
        let mut marker = Self::default();
        if let Some(raw) = raw {
            marker.bytes[..raw.len()].copy_from_slice(raw.as_bytes());
            marker.len = raw.len() as u8;
        }
        marker
    }

    fn text(&self) -> &str {
        if self.len == 1 && let Some(checked) = self.task {
            return if checked { "☑" } else { "☐" };
        }
        match self.len {
            0 => "",
            1 => "•",
            len => str::from_utf8(&self.bytes[..usize::from(len)]).unwrap(),
        }
    }
}

impl Document {
    pub(super) fn new(markdown: &str) -> Self {
        Self::with_row_limit(markdown, MAX_ROWS, true, false)
    }

    pub(super) fn excerpt(markdown: &str) -> Self {
        Self::with_row_limit(markdown, MAX_ROWS, true, true)
    }

    pub(super) fn graph_detail(markdown: &str) -> Self {
        Self::with_row_limit(markdown, 8192, false, false)
    }

    fn with_row_limit(markdown: &str, row_limit: usize, rich: bool, excerpt: bool) -> Self {
        let mut truncated = markdown.len() > MAX_BYTES;
        let markdown = bounded_prefix(markdown, MAX_BYTES);
        let may_link = rich && markdown.contains("](");
        let mut source = Vec::new();
        let mut blocks: Vec<Block> = Vec::new();
        let mut table_cells = 0;
        let mut remaining = MAX_BYTES;
        let mut shows = false;
        let mut open: Option<(Block, &str, String)> = None;
        let (mut occurrences, mut requests) = (0, 0);
        let mut at = 0;
        let mut lines = note_lines(markdown).peekable();
        'read: while let Some(mut line) = lines.next() {
            if !matches!(line.fence, Some(FenceLine::Source))
                && let Some((mut block, info, source)) = open.take()
            {
                block.fence = Some(if info != MERMAID {
                    Fence::Quote(Quote::new(info, source, &blocks))
                } else {
                    let request = if !matches!(line.fence, Some(FenceLine::Close)) {
                        Err("Unclosed Mermaid fence")
                    } else if occurrences > MAX_FENCES || source.len() > note_mermaid::MAX_SOURCE_BYTES {
                        Err("Mermaid diagram exceeds limits")
                    } else {
                        requests += 1;
                        Ok(requests - 1)
                    };
                    Fence::Diagram { source: Arc::from(source), request }
                });
                blocks.push(block);
            }
            if blocks.len() + table_cells >= row_limit {
                truncated = true;
                break;
            }
            let mut marker = Marker::new(line.marker);
            let quotes = line.quotes.min(3) as u8;
            let list_columns = line.list_columns.min(12) as u8;
            match line.fence {
                Some(FenceLine::Open(info)) => {
                    occurrences += usize::from(info == MERMAID);
                    shows = true;
                    if info != MERMAID {
                        // Its text is of the file, so what is typed there is where it is from.
                        at = offset_in(markdown, info).unwrap_or(at);
                    }
                    if may_link {
                        source.push(SourceLine { text: "", spaces: 0, limit: 0 });
                    }
                    open = Some((Block {
                        at, text: "".into(), kind: NoteKind::Code, quotes, list_columns, marker,
                        links: Vec::new(), styles: Vec::new(), math: Vec::new(), fence: None, table: None,
                        continues: false,
                    }, info, String::new()));
                    continue;
                }
                Some(FenceLine::Close) => continue,
                _ => {}
            }
            if rich && line.kind == NoteKind::Prose {
                if marker.len > 0 {
                    if let Some(rest) = line.text.get(3..)
                        && (rest.is_empty() || rest.starts_with([' ', '\t']))
                    {
                        marker.task = match &line.text.as_bytes()[..3] {
                            b"[x]" | b"[X]" => Some(true),
                            b"[ ]" | b"[\t]" => Some(false),
                            _ => None,
                        };
                        if marker.task.is_some() {
                            line.text = rest.trim_start_matches([' ', '\t']);
                        }
                    }
                } else if let Some(header) = rich::cells(line.text)
                    && let Some(delimiter) = lines.peek().filter(|next| next.kind == NoteKind::Prose
                        && next.marker.is_none() && (next.quotes, next.list_columns) == (line.quotes, line.list_columns))
                    && let Some(dividers) = rich::cells(delimiter.text).filter(|parts| parts.len() == header.len())
                    && let Some(aligns) = dividers.into_iter().map(rich::alignment).collect::<Option<Arc<[Align]>>>()
                {
                    lines.next();
                    shows = true;
                    at = offset_in(markdown, line.text).unwrap_or(at);
                    let (mut cells, mut header) = (header, true);
                    loop {
                        if blocks.len() + table_cells + cells.len() >= row_limit {
                            truncated = true;
                            break 'read;
                        }
                        table_cells += cells.len();
                        let (table, cut) = table_row(cells, aligns.clone(), header, &mut remaining);
                        blocks.push(Block {
                            at, text: "".into(), kind: NoteKind::Prose, quotes, list_columns, marker,
                            links: Vec::new(), styles: Vec::new(), math: Vec::new(), fence: None,
                            table: Some(Box::new(table)), continues: false,
                        });
                        if may_link {
                            source.push(SourceLine { text: "", spaces: 0, limit: 0 });
                        }
                        if cut {
                            truncated = true;
                            break 'read;
                        }
                        let Some(next) = lines.peek().filter(|next| next.kind == NoteKind::Prose
                            && next.marker.is_none() && (next.quotes, next.list_columns) == (line.quotes, line.list_columns))
                            .and_then(|next| rich::cells(next.text))
                            .filter(|next| next.len() <= aligns.len()) else { break };
                        at = lines.next().and_then(|line| offset_in(markdown, line.text)).unwrap_or(at);
                        cells = next;
                        header = false;
                    }
                    continue;
                }
            }
            // A line without text of its own is where the text before it was.
            at = offset_in(markdown, line.text).unwrap_or(at);
            match line.kind {
                NoteKind::Underline(level) => {
                    for block in blocks.iter_mut().rev() {
                        if block.kind != NoteKind::Prose || block.table.is_some()
                            || (block.quotes, block.list_columns) != (quotes, list_columns)
                        {
                            break;
                        }
                        block.kind = NoteKind::Heading(level);
                        if block.marker.len != 0 {
                            break;
                        }
                    }
                    continue;
                }
                NoteKind::Blank
                    if blocks.last().is_none_or(|last| last.kind == NoteKind::Blank) =>
                {
                    continue;
                }
                NoteKind::Heading(_) if line.text.is_empty() && marker.len == 0 => continue,
                _ => {}
            }
            let (text, cut) = normalized(line.text.into(), line.spaces, line.kind, remaining, &mut []);
            if let Some((block, info, source)) = &mut open {
                if source.is_empty() && *info == MERMAID {
                    block.at = at;
                }
                source.push_str(&text);
                source.push('\n');
                remaining = remaining.saturating_sub(text.len() + 1);
            } else {
                let continues = line.kind == NoteKind::Prose && marker.len == 0
                    && blocks.last().is_some_and(|last| {
                        last.kind == NoteKind::Prose && last.table.is_none()
                            && (last.quotes, last.list_columns) == (quotes, list_columns)
                    });
                if may_link {
                    source.push(SourceLine { text: line.text, spaces: line.spaces, limit: remaining });
                }
                remaining -= text.len();
                shows |= !text.trim().is_empty() || marker.len != 0 || line.kind == NoteKind::Rule;
                blocks.push(Block {
                    at, text, links: Vec::new(), kind: line.kind, quotes, list_columns, marker,
                    styles: Vec::new(), math: Vec::new(), fence: None, table: None,
                    continues,
                });
            }
            if cut {
                truncated = true;
                break;
            }
        }
        if let Some((mut block, info, source)) = open {
            block.fence = Some(if info == MERMAID {
                Fence::Diagram { source: Arc::from(source), request: Err("Unclosed Mermaid fence") }
            } else {
                Fence::Quote(Quote::new(info, source, &blocks))
            });
            blocks.push(block);
        }
        if !shows {
            blocks.clear();
        } else if blocks.last().is_some_and(|block| block.kind == NoteKind::Blank) {
            blocks.pop();
        }
        if may_link {
            recognize_links(&mut blocks, &source);
        }
        if blocks.iter().any(|block| block.continues || block.kind != NoteKind::Code
            && (block.text.contains('$') || (rich && block.text.contains(['*', '_', '~', '`', '\\']))))
        {
            blocks = math_blocks(blocks);
        }
        if rich {
            let len = blocks.len();
            for (index, block) in blocks.iter_mut().enumerate() {
                let partial = (truncated || excerpt) && index + 1 == len;
                if let Some(table) = &mut block.table {
                    let last = table.cells.len() - 1;
                    for (index, cell) in table.cells.iter_mut().enumerate() {
                        rich::format(cell);
                        rich::bare_links(cell, partial && index == last);
                    }
                } else if matches!(block.kind, NoteKind::Prose | NoteKind::Heading(_)) {
                    rich::format(block);
                    rich::bare_links(block, partial);
                } else if block.kind == NoteKind::Code {
                    rich::bare_links(block, partial);
                }
            }
        }
        Self { blocks: blocks.into_boxed_slice(), truncated, row_limit }
    }

    pub(super) fn mark_truncated(&mut self) {
        self.truncated = true;
    }

    /// Whether it has a fence that shows code of a file.
    pub(super) fn quotes(&self) -> bool {
        self.blocks.iter().any(|block| matches!(block.fence, Some(Fence::Quote(_))))
    }

    /// Has its fences show `excerpts`.
    pub(super) fn quote(&mut self, excerpts: &[Arc<NoteExcerpt>]) {
        for block in &mut self.blocks {
            if let Some(Fence::Quote(quote)) = &mut block.fence {
                quote.excerpt = excerpts.iter().filter(|excerpt| *excerpt.info == *quote.info).nth(quote.nth).cloned();
            }
        }
    }

    pub(super) fn diagrams(&self, width: u16) -> impl Iterator<Item = (&Arc<str>, u16)> {
        let mut lists = Lists::default();
        self.blocks.iter().filter_map(move |block| {
            let list = lists.indent(block);
            let Some(Fence::Diagram { source, request: Ok(_) }) = &block.fence else { return None };
            let inset = Inset::new(block, list, width);
            // In few widths, as each is drawn anew.
            Some((source, (inset.room + 2 * inset.code) & !3))
        })
    }

    pub(super) fn images(&self) -> impl Iterator<Item = &SharedString> {
        self.blocks.iter().flat_map(|block| {
            block.links.iter().chain(block.table.iter().flat_map(|table| table.cells.iter().flat_map(|cell| &cell.links)))
        }).filter_map(|link| match &link.target {
            Target::Image(path) => Some(path),
            _ => None,
        })
    }

    pub(super) fn wrap(&self, width: u16) -> Vec<Row> {
        self.wrap_art(width, &[], &Pictures::new())
    }

    pub(super) fn wrap_art(&self, width: u16, diagrams: &[DiagramState], pictures: &Pictures) -> Vec<Row> {
        let mut flow = Flow::new(self, width, diagrams, pictures);
        let complete = (0..self.blocks.len()).all(|index| flow.lay(index));
        let mut rows = flow.rows;
        let truncated = self.truncated || !complete;
        if truncated {
            rows.items.truncate(self.row_limit - 1);
            rows.budget = 1;
            rows.gap = Style::of(NoteKind::Prose).after;
            rows.push(NoteKind::Prose, Inset::default(), Marker::default(),
                "Note cut at preview limit".into(), Art::Footer);
        }
        rows.items
    }
}

/// What of a note's Markdown a click is on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Hit {
    /// Its place in the Markdown, and how far below the top of the text the row is that shows it.
    Text(usize, f32),
    /// The box of the task whose text starts here.
    Task(usize),
}

impl Document {
    /// What of `markdown`, which this is the document of, is `x` from the left and `y` from the top of its text.
    pub(super) fn hit(
        &self, markdown: &str, width: u16, (diagrams, pictures): (&[DiagramState], &Pictures),
        [x, y]: [f32; 2], window: &Window,
    ) -> Hit {
        let mut flow = Flow::new(self, width, diagrams, pictures);
        for (index, block) in self.blocks.iter().enumerate() {
            let first = flow.rows.items.len();
            if !flow.lay(index) {
                break;
            }
            let rows = &flow.rows.items[first..];
            let Some(at) = rows.iter().position(|shown| shown.slots.end as f32 > y) else { continue };
            let left = f32::from(rows[at].inset.quote + rows[at].inset.list);
            if at == 0 && block.marker.task.is_some() && (left - 24. ..left - 1.).contains(&x) {
                return Hit::Task(block.at);
            }
            let top = rows[at].slots.start as f32;
            if matches!(block.fence, Some(Fence::Quote(_))) {
                return Hit::Text(block.at, top);
            }
            let end = self.blocks[index..].iter().map(|next| next.at).find(|&next| next > block.at).unwrap_or(markdown.len());
            let source = &markdown[block.at..end];
            let place = if let Art::Table { cells, .. } = &rows[at].art {
                let x = x - left;
                let column = cells.partition_point(|cell| f32::from(cell.left + cell.width) <= x).min(cells.len() - 1);
                let cell = &cells[column];
                let line = source.lines().next().unwrap_or_default();
                let Some(source) = rich::cells(line).and_then(|parts| parts.get(column).copied()) else {
                    return Hit::Text(block.at + line.len(), top);
                };
                let y = y - top;
                let at = cell.rows.iter().position(|shown| shown.slots.end as f32 > y).unwrap_or(cell.rows.len().max(1) - 1);
                offset_in(markdown, source).unwrap_or(block.at)
                    + place_in(source, &cell.rows, at, x - f32::from(cell.left), window)
            } else {
                block.at + place_in(source, rows, at, x, window)
            };
            return Hit::Text(place, top);
        }
        let top = flow.rows.items.last().map_or(0, |last| last.slots.start);
        Hit::Text(markdown.trim_end_matches('\n').len(), top as f32)
    }

    /// The one of `lines`, counted from 1, that shows `y` pixels under the top of `rows`, which are both
    /// this document's. The space over a block is the block's.
    pub(super) fn line_at(&self, lines: &NoteLines, rows: &[Row], y: f64) -> Option<usize> {
        // The footer is of no block, and there is none if all that it follows shows nothing.
        let row = rows.get(rows.partition_point(|row| row.slots.end as f64 <= y)).filter(|row| y >= 0. && !row.is_footer())?;
        Some(lines.holding(self.blocks[row.block].at))
    }

    /// From where to where those of `lines` in `shown` show in `rows`, which are both this document's.
    pub(super) fn span(&self, lines: &NoteLines, rows: &[Row], shown: &RangeInclusive<usize>) -> Option<Range<usize>> {
        let start = lines.start(*shown.start())?;
        let end = lines.start(shown.end() + 1).unwrap_or(usize::MAX);
        let [first, last] = [start, end].map(|at| {
            let block = self.blocks.partition_point(|block| block.at < at);
            rows.partition_point(|row| row.block < block && !row.is_footer())
        });
        let shown = rows.get(first..last)?;
        Some(shown.first()?.slots.start..shown.last()?.slots.end)
    }

    /// The first row of what the byte `at` of the Markdown is in.
    pub(super) fn row_of(&self, at: usize, width: u16, diagrams: &[DiagramState], pictures: &Pictures) -> usize {
        let mut flow = Flow::new(self, width, diagrams, pictures);
        let mut row = 0;
        for index in 0..self.blocks.partition_point(|block| block.at <= at) {
            let laid = flow.rows.items.len();
            if !flow.lay(index) {
                break;
            }
            row = flow.rows.items.get(laid).map_or(row, |first| first.slots.start);
        }
        row
    }
}

/// Whether `line` and the one `under` it are the head of a table.
pub(super) fn heads_table(line: &str, under: &str) -> bool {
    rich::cells(line).zip(rich::cells(under))
        .is_some_and(|(head, dividers)| head.len() == dividers.len() && dividers.into_iter().all(|cell| rich::alignment(cell).is_some()))
}

/// The cells of a row of a table that hold something, as text.
pub(super) fn cell_texts(row: &str) -> Vec<String> {
    rich::cells(row).unwrap_or_default().into_iter().filter_map(plain_text).collect()
}

/// The first block of `markdown` as text on one line, if it has some: without its marks, but code keeps
/// its backticks and a numbered item its number.
pub(super) fn plain_text(markdown: &str) -> Option<String> {
    let document = Document::excerpt(markdown);
    let first = document.blocks.first().filter(|block| block.kind != NoteKind::Code)?;
    let mut shown = String::new();
    if first.marker.len > 1 {
        shown.push_str(first.marker.text().trim_end_matches(['.', ')']));
        shown.push_str(". ");
    }
    for (index, block) in document.blocks.iter().enumerate() {
        if index > 0 {
            if block.kind != first.kind || block.marker.len > 0 || block.table.is_some() {
                break;
            }
            shown.push(' ');
        }
        let mut at = 0;
        for run in block.styles.iter().filter(|run| run.style & CODE != 0) {
            let _ = write!(shown, "{}`{}`", &block.text[at..run.at.start], &block.text[run.at.clone()]);
            at = run.at.end;
        }
        shown.push_str(&block.text[at..]);
    }
    Some(shown.trim().to_owned()).filter(|shown| !shown.is_empty())
}

/// The byte of `source` that shows `x` from the left in the row `at` of `rows`, which are its text.
fn place_in(source: &str, rows: &[Row], at: usize, x: f32, window: &Window) -> usize {
    let Some(row) = rows.get(at) else { return 0 };
    if !matches!(row.art, Art::Text | Art::Inline(_)) {
        return 0;
    }
    let column = row.index_at(x, window);
    let before = &row.text[..column];
    let shown = rows[..at].iter().filter(|row| matches!(row.art, Art::Text | Art::Inline(_)))
        .flat_map(|row| row.text.chars()).chain(before.chars());
    let place = written_place(source, shown);
    let rest = &source[place..];
    // After a space is before the word.
    if before.ends_with(char::is_whitespace) || column == 0 && at > 0 {
        place + rest.len() - rest.trim_start_matches([' ', '\t', '\n', '\r']).len()
    } else {
        place
    }
}

/// The byte of `source` after as much of it as shows `shown`, whose marks do not show.
fn written_place(source: &str, shown: impl Iterator<Item = char>) -> usize {
    let mut place = 0;
    for c in shown.filter(|c| !c.is_whitespace()) {
        let mut at = place;
        while let Some(next) = source[at..].chars().next() {
            if next == c {
                place = at + next.len_utf8();
                break;
            }
            // Where a link goes does not show.
            at += match source[at..].strip_prefix(']').and_then(destination) {
                Some((_, len)) => 1 + len,
                None => next.len_utf8(),
            };
        }
    }
    place
}

/// The lists that a block is in: the column that the text of each starts at, and how far that is moved in.
#[derive(Default)]
struct Lists(Vec<(u8, u16)>);

impl Lists {
    /// How far the lists that `block` is in move it, which comes after the one before.
    fn indent(&mut self, block: &Block) -> u16 {
        let item = block.marker.len > 0;
        // An item is in the lists whose text starts no further right than its mark.
        let column = if item { block.list_columns.saturating_sub(block.marker.len + 1) } else { block.list_columns };
        while self.0.last().is_some_and(|&(text, _)| text > column) {
            self.0.pop();
        }
        if item {
            self.0.push((block.list_columns, note_style::mark_width(block.marker.len, block.marker.task.is_some()) + note_style::MARK_GAP));
        }
        self.0.iter().map(|&(_, indent)| indent).sum()
    }
}

/// Lays out the blocks of a document, each below the one before.
struct Flow<'a> {
    document: &'a Document,
    width: u16,
    diagrams: &'a [DiagramState],
    pictures: &'a Pictures,
    lists: Lists,
    /// The columns of the table that is laid out.
    columns: Vec<Column>,
    rows: Rows,
}

impl<'a> Flow<'a> {
    fn new(document: &'a Document, width: u16, diagrams: &'a [DiagramState], pictures: &'a Pictures) -> Self {
        let rows = Rows { items: Vec::new(), block: 0, budget: document.row_limit, gap: 0, widths: note_style::widths() };
        Self { document, width, diagrams, pictures, lists: Lists::default(), columns: Vec::new(), rows }
    }

    /// The space above the block `index`.
    fn gap(&self, index: usize) -> u16 {
        let blocks = &self.document.blocks;
        let block = &blocks[index];
        let Some(last) = blocks[..index].iter().rposition(|block| block.kind != NoteKind::Blank) else { return 0 };
        let above = &blocks[last];
        let beside = last + 1 == index;
        match (&block.table, &above.table) {
            (Some(row), Some(_)) if beside && !row.header => return note_style::ROW_GAP,
            _ if beside && block.continues => return 0,
            _ if beside && [block, above].iter().all(|block| block.kind == NoteKind::Code && block.fence.is_none())
                && block.marker.len == 0 => return 0,
            _ => {}
        }
        let after = if above.table.is_some() { TABLE_AFTER } else { Style::of(above.kind).after };
        after + Style::of(block.kind).before
    }

    /// Adds the rows of the block `index`, the next one. Returns whether all of them had room.
    fn lay(&mut self, index: usize) -> bool {
        let blocks = &self.document.blocks;
        let block = &blocks[index];
        let list = self.lists.indent(block);
        if block.kind == NoteKind::Blank {
            return true;
        }
        let inset = Inset::new(block, list, self.width);
        self.rows.gap = self.gap(index);
        self.rows.block = index;
        if let Some(table) = &block.table {
            if table.header {
                let body = blocks[index + 1..].iter().map_while(|block| block.table.as_deref().filter(|row| !row.header));
                self.columns = columns(&std::iter::once(&**table).chain(body).collect::<Vec<_>>(), inset.room, &self.rows.widths, self.pictures);
            }
            return wrap_table(&mut self.rows, inset, table, &self.columns, self.pictures);
        }
        wrap_block(&mut self.rows, block, inset, self.diagrams, self.pictures)
    }
}

/// Adds the rows of `block`, which is no row of a table. Returns whether all of them had room.
fn wrap_block(rows: &mut Rows, block: &Block, inset: Inset, diagrams: &[DiagramState], pictures: &Pictures) -> bool {
    let mut marker = block.marker;
    if let Some(Fence::Quote(quote)) = &block.fence {
        return quote.lay(rows, inset, marker);
    }
    if let Some(Fence::Diagram { source, request }) = &block.fence {
        let status = match request.map(|index| diagrams.get(index)) {
            Ok(Some(DiagramState::Shown(Ok(diagram)) | DiagramState::Old(Ok(diagram)))) => {
                return rows.push(block.kind, inset, marker, "".into(), Art::Diagram(diagram.clone()));
            }
            Ok(Some(DiagramState::Shown(Err(failure)) | DiagramState::Old(Err(failure)))) => Some(failure.label()),
            Ok(_) => None,
            Err(label) => Some(label),
        };
        if let Some(label) = status {
            if !rows.push(block.kind, inset, marker, label.into(), Art::Diagnostic) {
                return false;
            }
            marker = Marker::default();
        }
        let source = source.strip_suffix('\n').unwrap_or(source);
        return wrap_text(rows, block.kind, inset, &mut marker, source, (&[], &[], &[]), pictures);
    }
    if let [run] = block.math.as_slice()
        && run.display
        && block.kind == NoteKind::Prose
        && block.links.is_empty()
        && block.text.trim().len() == run.at.len()
        && let InlineArt::Math(Some(formula)) = &run.art
    {
        rows.push(block.kind, inset, marker, "".into(), Art::Display(formula.clone()))
    } else {
        wrap_text(rows, block.kind, inset, &mut marker, &block.text, (&block.math, &block.links, &block.styles), pictures)
    }
}

/// Where `part`, if it is a slice of `text`, starts in it.
fn offset_in(text: &str, part: &str) -> Option<usize> {
    (part.as_ptr() as usize).checked_sub(text.as_ptr() as usize).filter(|&at| at <= text.len())
}

fn table_row(cells: Vec<&str>, aligns: Arc<[Align]>, header: bool, remaining: &mut usize) -> (TableRow, bool) {
    let mut cut = false;
    let cells = cells.into_iter().map(|text| {
        let text = if text.contains(r"\|") { Cow::Owned(text.replace(r"\|", "|")) } else { Cow::Borrowed(text) };
        let raw = SourceLine { text: &text, spaces: 0, limit: *remaining };
        let (text, shortened) = normalized(Cow::Borrowed(raw.text), 0, NoteKind::Prose, *remaining, &mut []);
        *remaining -= text.len();
        cut |= shortened;
        let mut cell = Block {
            at: 0, text, kind: NoteKind::Prose, quotes: 0, list_columns: 0, marker: Marker::default(),
            links: Vec::new(), styles: Vec::new(), math: Vec::new(), fence: None, table: None,
            continues: false,
        };
        if raw.text.contains("](") {
            inline_links(&mut cell, raw, &[], &mut (0, 0));
        }
        parse_math(&mut cell);
        cell
    }).collect();
    (TableRow { cells, aligns, header }, cut)
}

fn recognize_links(mut blocks: &mut [Block], mut source: &[SourceLine<'_>]) {
    while !blocks.is_empty() {
        let count = 1 + blocks[1..].iter().take_while(|block| block.continues).count();
        let (mut paragraph, rest) = blocks.split_at_mut(count);
        let (mut lines, next) = source.split_at(count);
        let mut code = (0, 0);
        while let Some((line, following)) = paragraph.split_first_mut() {
            let (raw, later) = lines.split_first().unwrap();
            if matches!(line.kind, NoteKind::Prose | NoteKind::Heading(_)) {
                inline_links(line, *raw, later, &mut code);
            }
            paragraph = following;
            lines = later;
        }
        blocks = rest;
        source = next;
    }
}

fn inline_links(line: &mut Block, raw: SourceLine<'_>, following: &[SourceLine<'_>], code: &mut (usize, usize)) {
    if code.0 > 0 {
        code.0 -= 1;
        return;
    }
    let text = raw.text;
    let mut at = std::mem::take(&mut code.1);
    let mut brackets = Vec::new();
    let mut images = 0;
    let mut links = Vec::new();
    let mut shown = String::new();
    let mut copied = 0;
    let mut math = note_math::spans(text).into_iter().peekable();
    while let Some(next) = text[at..].find(['[', ']', '\\', '`', '!']) {
        at += next + 1;
        while math.peek().is_some_and(|span| span.range.end < at) {
            math.next();
        }
        if let Some(span) = math.peek().filter(|span| span.range.start < at) {
            at = span.range.end;
            continue;
        }
        match text.as_bytes()[at - 1] {
            b'\\' if text.as_bytes().get(at).is_some_and(u8::is_ascii_punctuation) => at += 1,
            b'`' => {
                let extra = text[at..].bytes().take_while(|&byte| byte == b'`').count();
                at += extra;
                if let Some(end) = closing_ticks(&text[at..], extra + 1) {
                    at += end;
                } else if let Some((lines, end)) = following.iter().enumerate().find_map(|(i, line)| {
                    closing_ticks(line.text, extra + 1).map(|end| (i, end))
                }) {
                    *code = (lines, end);
                    break;
                }
            }
            b'!' if text.as_bytes().get(at) == Some(&b'[') => {
                at += 1;
                brackets.push((at - 2, true));
                images += 1;
            }
            b'[' => brackets.push((at - 1, false)),
            b']' => {
                let Some((open, image)) = brackets.pop() else { continue };
                images -= usize::from(image);
                let Some((url, len)) = destination(&text[at..]) else { continue };
                let label = &text[open + 1 + usize::from(image)..at - 1];
                let dest = at;
                at += len;
                if images > 0 {
                    continue;
                }
                let target = if image && brackets.is_empty() {
                    Target::Image(url.into())
                } else if !image && !label.trim().is_empty() && link_destination(url) {
                    Target::Link(url.into())
                } else {
                    let start = shown.len() + dest - copied;
                    links.push(InlineLink { label: start..start + len, target: Target::Literal });
                    continue;
                };
                // Markdown links cannot contain another link.
                brackets.clear();
                shown.push_str(&text[copied..open]);
                let start = shown.len();
                links.retain(|link| link.label.end <= start);
                let label = if image { label.trim() } else { label };
                shown.push_str(if label.is_empty() { "[image]" } else { label });
                links.push(InlineLink { label: start..shown.len(), target });
                copied = at;
            }
            _ => {}
        }
    }
    if !links.is_empty() {
        shown.push_str(&text[copied..]);
        let (shown, _) = normalized(shown.into(), raw.spaces, line.kind, raw.limit, &mut links);
        links.retain_mut(|link| {
            link.label.end = link.label.end.min(shown.len());
            link.label.start < link.label.end
        });
        line.text = shown;
        line.links = links;
    }
}

fn link_destination(url: &str) -> bool {
    url.starts_with("easl:")
        || url.strip_prefix("http://").or_else(|| url.strip_prefix("https://"))
            .is_some_and(|rest| !rest.is_empty() && !rest.chars().any(char::is_whitespace))
        || content_links::file_line(url).is_some()
        || file_open::media_link(url)
}

fn closing_ticks(text: &str, length: usize) -> Option<usize> {
    let mut end = 0;
    while let Some(at) = text[end..].find('`') {
        let start = end + at;
        let run = text[start..].bytes().take_while(|&byte| byte == b'`').count();
        end = start + run;
        if run == length {
            return Some(end);
        }
    }
    None
}

fn destination(text: &str) -> Option<(&str, usize)> {
    let dest = text.strip_prefix('(')?.trim_start_matches([' ', '\t']);
    let (url, rest) = if let Some(angle) = dest.strip_prefix('<') {
        let end = angle.find(['<', '>'])?;
        let (url, rest) = angle.split_at(end);
        (url, rest.strip_prefix('>')?)
    } else {
        let mut depth = 0;
        let mut end = dest.len();
        let mut escaped = false;
        for (at, c) in dest.char_indices() {
            match c {
                ' ' | '\t' => { end = at; break; }
                _ if escaped => {}
                '(' if depth == 32 => return None,
                '(' => depth += 1,
                ')' if depth == 0 => { end = at; break; }
                ')' => depth -= 1,
                '<' | '>' => return None,
                _ => {}
            }
            escaped = !escaped && c == '\\';
        }
        if depth != 0 {
            return None;
        }
        dest.split_at(end)
    };
    let mut tail = rest.trim_start_matches([' ', '\t']);
    if rest.len() != tail.len() && !tail.starts_with(')') {
        let close = match tail.as_bytes().first()? {
            b'(' => ')',
            b'"' => '"',
            b'\'' => '\'',
            _ => return None,
        };
        let mut escaped = false;
        let mut end = None;
        for (at, c) in tail[1..].char_indices() {
            if !escaped && c == close {
                end = Some(at + 2);
                break;
            }
            if !escaped && close == ')' && c == '(' {
                return None;
            }
            escaped = !escaped && c == '\\';
        }
        tail = tail[end?..].trim_start_matches([' ', '\t']);
    }
    Some((url, text.len() - tail.strip_prefix(')')?.len()))
}

fn math_blocks(blocks: Vec<Block>) -> Vec<Block> {
    let mut out = Vec::with_capacity(blocks.len());
    let mut blocks = blocks.into_iter().peekable();
    while let Some(mut block) = blocks.next() {
        let same_paragraph = |next: &Block| next.continues && block.kind == next.kind;
        if blocks.peek().is_some_and(&same_paragraph) {
            let mut text = String::from(block.text);
            let mut from = 0;
            while blocks.peek().is_some_and(&same_paragraph) {
                // A line this long was broken by an editor or an agent, and is broken anew here. A
                // shorter one ends where who wrote it wanted that.
                let line = &text[from..];
                let wrapped = line.chars().count() >= WRAPPED && !line.ends_with('\\');
                text.push(if wrapped { ' ' } else { '\n' });
                let mut next = blocks.next().unwrap();
                from = text.len();
                for link in &mut next.links {
                    link.label = link.label.start + from..link.label.end + from;
                }
                block.links.append(&mut next.links);
                text.push_str(&next.text);
            }
            block.text = text.into_boxed_str();
        }
        parse_math(&mut block);
        out.push(block);
    }
    out
}

fn parse_math(block: &mut Block) {
    if !matches!(block.kind, NoteKind::Prose | NoteKind::Heading(_)) || !block.text.contains('$') {
        return;
    }
    let mut spans = note_math::spans(&block.text);
    // Keep each math span within a single link label or outside links.
    let mut links = block.links.iter().peekable();
    spans.retain(|span| {
        while links.peek().is_some_and(|link| link.label.end <= span.range.start) {
            links.next();
        }
        links.peek().is_none_or(|link| span.range.end <= link.label.start
            || (matches!(link.target, Target::Link(_)) && link.label.start <= span.range.start && span.range.end <= link.label.end))
    });
    let mut edges = block.links.iter_mut()
        .flat_map(|link| [&mut link.label.start, &mut link.label.end]).peekable();
    let mut removed = 0;
    let mut decode = |start, end| note_math::literal_dollars(&block.text[start..end], |at| {
        while edges.peek().is_some_and(|edge| **edge <= start + at) {
            *edges.next().unwrap() -= removed;
        }
        removed += 1;
    });
    if spans.is_empty() {
        if let Cow::Owned(text) = decode(0, block.text.len()) {
            block.text = text.into_boxed_str();
        }
    } else {
        let mut text = String::with_capacity(block.text.len());
        let mut end = 0;
        for span in spans {
            text.push_str(&decode(end, span.range.start));
            let start = text.len();
            text.push_str(&block.text[span.range.clone()]);
            block.math.push(InlineRun {
                at: start..text.len(),
                display: span.display,
                art: InlineArt::Math(Formula::parse(span.latex, span.display).map(Arc::new)),
            });
            end = span.range.end;
        }
        text.push_str(&decode(end, block.text.len()));
        block.text = text.into_boxed_str();
    }
    for edge in edges {
        *edge -= removed;
    }
}

fn wrap_text(
    rows: &mut Rows, kind: NoteKind, inset: Inset, marker: &mut Marker,
    text: &str, (math, links, styles): (&[InlineRun], &[InlineLink], &[StyleRun]), pictures: &Pictures,
) -> bool {
    let prose = kind != NoteKind::Code;
    let (look, widths) = (inset.style(kind), Arc::clone(&rows.widths));
    let mut images = links.iter().filter_map(|link| Some(InlineRun {
        at: link.label.clone(), display: false, art: InlineArt::Image(link.picture(pictures)?.clone()),
    })).peekable();
    let runs = if images.peek().is_some() {
        let mut runs: Vec<_> = math.iter().cloned().chain(images).collect();
        runs.sort_unstable_by_key(|run| run.at.start);
        Cow::Owned(runs)
    } else {
        Cow::Borrowed(math)
    };
    let mut links = links.iter().filter(|link| link.picture(pictures).is_none()).peekable();
    let mut runs_at_breaks = runs.iter().peekable();
    // A physical newline inside a typeset formula is not a row break.
    let breaks = text.match_indices('\n').map(|(at, _)| at).filter(|&at| {
        while runs_at_breaks.peek().is_some_and(|run| run.at.end <= at) {
            runs_at_breaks.next();
        }
        !runs_at_breaks.peek().is_some_and(|run| run.at.start < at && run.art.size(inset.room).is_some())
    });
    let mut base = 0;
    for line_end in breaks.chain(std::iter::once(text.len())) {
        let line = &text[base..line_end];
        let ascii = line.is_ascii();
        let mut start = 0;
        loop {
            let first = runs.partition_point(|run| run.at.end <= base + start);
            if start != 0 && prose && runs.get(first).is_none_or(|run| run.at.start > base + start) {
                let rest = &line[start..];
                start += rest.grapheme_indices(true).find(|(at, cluster)| !cluster.chars().all(break_space)
                    || (inline_style(styles, base + start + at) & rich::CODE != 0))
                    .map_or(rest.len(), |(at, _)| at);
                if start == line.len() {
                    break;
                }
            }
            let text = &line[start..];
            let start_at = base + start;
            let mut next = first;
            let mut next_style = styles.partition_point(|style| style.at.end <= start_at);
            let mut at = 0;
            let units = std::iter::from_fn(|| {
                let position = start_at + at;
                while runs.get(next).is_some_and(|run| run.at.end <= position) {
                    next += 1;
                }
                let tail = text.get(at..).filter(|tail| !tail.is_empty())?;
                let next_run = runs.get(next);
                let run = next_run.filter(|run| run.at.start <= position);
                let unit = if let Some(run) = run
                    && run.at.start == position
                    && let Some([width, _]) = run.art.size(inset.room)
                {
                    Unit {
                        source_bytes: run.at.len(),
                        painted_bytes: 0,
                        width,
                        space: false,
                    }
                } else {
                    while styles.get(next_style).is_some_and(|style| style.at.end <= position) {
                        next_style += 1;
                    }
                    let rich = styles.get(next_style).filter(|style| style.at.start <= position).map_or(0, |run| run.style);
                    // Math that is not drawn shows as its source.
                    let marks = if run.is_some() { rich | rich::CODE } else { rich };
                    let (cluster, space) = if ascii {
                        (&tail[..1], tail.as_bytes()[0].is_ascii_whitespace())
                    } else {
                        let boundary = next_run.map_or(tail.len(), |run| {
                            let end = if position < run.at.start { run.at.start } else { run.at.end };
                            (end - position).min(tail.len())
                        });
                        let cluster = tail[..boundary].graphemes(true).next().unwrap();
                        (cluster, cluster.chars().all(break_space))
                    };
                    Unit {
                        source_bytes: cluster.len(), painted_bytes: cluster.len(),
                        width: widths.of(cluster, &look, !prose, marks, inset.table),
                        space: run.is_none() && rich & rich::CODE == 0 && space,
                    }
                };
                at += unit.source_bytes;
                Some(unit)
            });
            let (end, cut) = row_end(units, inset.room, prose);
            if end > 0 || !cut {
                let finish = start_at + end;
                let inline: Vec<_> = runs[first..].iter().take_while(|run| run.at.start < finish)
                    .map(|run| {
                        let start = run.at.start.max(start_at);
                        let end = run.at.end.min(finish);
                        (start - start_at..end - start_at, run.art.clone())
                    })
                    .collect();
                let art = if inline.is_empty() { Art::Text } else { Art::Inline(inline.into_boxed_slice()) };
                let styles = styles[styles.partition_point(|style| style.at.end <= start_at)..].iter()
                    .take_while(|style| style.at.start < finish)
                    .map(|style| StyleRun {
                        at: style.at.start.saturating_sub(start_at)..style.at.end.min(finish) - start_at,
                        style: style.style,
                    }).collect();
                if !rows.push_full(kind, inset, *marker, text[..end].into(), art, (row_links(&mut links, start_at, end), styles)) {
                    return false;
                }
            }
            if cut {
                return false;
            }
            *marker = Marker::default();
            if end == text.len() {
                break;
            }
            start += end;
        }
        base = line_end + 1;
    }
    true
}

fn inline_style(styles: &[StyleRun], at: usize) -> u8 {
    styles.get(styles.partition_point(|style| style.at.end <= at))
        .filter(|style| style.at.start <= at).map_or(0, |style| style.style)
}

/// A column of a table: where it is from the left of the table, and how wide.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Column {
    left: u16,
    width: u16,
    align: Align,
}

/// How wide `cell` is in one row, and how wide its longest word, link or code is.
fn cell_width(cell: &Block, header: bool, widths: &Widths, pictures: &Pictures) -> [f32; 2] {
    let look = Inset { header, ..Inset::default() }.style(cell.kind);
    let (mut all, mut word, mut longest) = (0., 0., 0_f32);
    let mut math = cell.math.iter().peekable();
    let mut images = cell.links.iter().filter_map(|link| Some((&link.label, link.picture(pictures)?))).peekable();
    for (at, cluster) in cell.text.grapheme_indices(true) {
        while images.peek().is_some_and(|(range, _)| range.end <= at) {
            images.next();
        }
        if let Some((range, picture)) = images.peek().filter(|(range, _)| range.start <= at) {
            if at == range.start {
                let width = picture.natural[0] as f32;
                all += width;
                word += width.min(note_style::LEAST_COLUMN);
                longest = longest.max(word);
            }
            continue;
        }
        while math.peek().is_some_and(|run| run.at.end <= at) {
            math.next();
        }
        let run = math.peek().filter(|run| run.at.start <= at);
        let marks = inline_style(&cell.styles, at) | if run.is_some() { rich::CODE } else { 0 };
        let width = match run.and_then(|run| Some((run.at.start == at, run.art.size(u16::MAX)?))) {
            Some((first, [width, _])) => if first { width } else { 0. },
            None => widths.of(cluster, &look, false, marks, true),
        };
        all += width;
        let whole = marks & rich::CODE != 0 || cell.links.iter().any(|link| link.label.contains(&at));
        word = if !whole && cluster.chars().all(break_space) { 0. } else { word + width };
        longest = longest.max(word);
    }
    [all.ceil(), longest.ceil()]
}

/// Whether a column of cells like this one reads best with its ends under each other: a number, maybe
/// with a sign and a short unit.
fn number(text: &str) -> bool {
    let text = text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '`'));
    let mut unit = 0;
    text.contains(|c: char| c.is_ascii_digit()) && text.chars().all(|c| {
        unit = if c.is_alphabetic() { unit + 1 } else { 0 };
        unit <= 2 && (c.is_alphanumeric() || matches!(c, ' ' | '.' | ',' | ':' | '%' | '+' | '-' | '−' | '~' | '×' | '/' | '$' | '€' | '£'))
    }) && text.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-' | '−' | '~' | '$' | '€' | '£' | '.'))
}

/// The columns of the table of `rows` in `room`, as a browser has them: each as wide as its widest cell if
/// all of them fit, or else as its longest word, and more where there is more to wrap. Where not even
/// that fits, the longest words break.
fn columns(rows: &[&TableRow], room: u16, widths: &Widths, pictures: &Pictures) -> Vec<Column> {
    let count = rows[0].aligns.len();
    let (mut natural, mut words) = (vec![0_f32; count], vec![0_f32; count]);
    for row in rows {
        for (column, cell) in row.cells.iter().enumerate() {
            let [all, word] = cell_width(cell, row.header, widths, pictures);
            natural[column] = natural[column].max(all);
            words[column] = words[column].max(word);
        }
    }
    let gaps = note_style::COLUMN_GAP * (count as u16 - 1);
    let (gap, inset) = if room > gaps + note_style::TABLE_INSET + 8 * count as u16 {
        (note_style::COLUMN_GAP, note_style::TABLE_INSET)
    } else {
        (0, 0)
    };
    let room = f32::from(room - inset - gap * (count as u16 - 1));
    let sum = |widths: &[f32]| widths.iter().sum::<f32>();
    let least: Vec<f32> = natural.iter().map(|width| width.min(note_style::LEAST_COLUMN)).collect();
    let words: Vec<f32> = words.iter().zip(&least).map(|(word, least)| word.max(*least)).collect();
    let wide: Vec<f32> = if sum(&natural) <= room {
        natural
    } else if sum(&words) <= room {
        let spare = (room - sum(&words)) / (sum(&natural) - sum(&words));
        words.iter().zip(&natural).map(|(word, natural)| (word + (natural - word) * spare).floor()).collect()
    } else if sum(&least) <= room {
        // The longest words break first.
        let capped = |cap: f32| words.iter().zip(&least).map(|(word, least)| word.min(cap).max(*least).floor()).collect::<Vec<_>>();
        let (mut low, mut high) = (0., room);
        for _ in 0..24 {
            let cap = (low + high) / 2.;
            if sum(&capped(cap)) <= room { low = cap } else { high = cap }
        }
        capped(low)
    } else {
        vec![(room / count as f32).floor(); count]
    };
    let body = || rows.iter().filter(|row| !row.header);
    let mut left = inset;
    wide.iter().zip(rows[0].aligns.iter()).enumerate().map(|(column, (&width, &align))| {
        let mut cells = body().filter_map(|row| row.cells.get(column)).filter(|cell| !cell.text.trim().is_empty()).peekable();
        let numbers = align == Align::Left && cells.peek().is_some() && cells.all(|cell| number(&cell.text));
        let align = if numbers { Align::Right } else { align };
        let at = Column { left, width: width.max(1.) as u16, align };
        left += at.width + gap;
        at
    }).collect()
}

fn wrap_table(rows: &mut Rows, inset: Inset, table: &TableRow, columns: &[Column], pictures: &Pictures) -> bool {
    let mut cells = Vec::with_capacity(columns.len());
    for (index, column) in columns.iter().enumerate() {
        let inset = Inset { room: column.width, align: column.align, table: true, header: table.header, ..Inset::default() };
        let mut wrapped = Rows { items: Vec::new(), block: 0, budget: rows.budget, gap: 0, widths: Arc::clone(&rows.widths) };
        if let Some(cell) = table.cells.get(index)
            && !wrap_text(&mut wrapped, cell.kind, inset, &mut Marker::default(), &cell.text, (&cell.math, &cell.links, &cell.styles), pictures)
        {
            return false;
        }
        rows.budget = wrapped.budget;
        cells.push(WrappedCell { rows: wrapped.items.into_boxed_slice(), left: column.left, width: column.width });
    }
    rows.push(NoteKind::Prose, inset, Marker::default(), "".into(), Art::Table {
        cells: cells.into_boxed_slice(), header: table.header,
    })
}

fn bounded_prefix(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let prefix = &text[..text.floor_char_boundary(limit)];
    before_last_cluster(prefix)
}

// A byte cut can split an emoji or a base character from its marks.
fn before_last_cluster(prefix: &str) -> &str {
    let end = prefix.grapheme_indices(true).next_back().map_or(0, |(at, _)| at);
    &prefix[..end]
}

fn normalized(
    text: Cow<'_, str>, spaces: usize, kind: NoteKind, limit: usize, links: &mut [InlineLink],
) -> (Box<str>, bool) {
    if spaces == 0 && !text.contains(['\t', '\u{2028}', '\u{2029}']) {
        let len = bounded_prefix(&text, limit).len();
        let cut = len < text.len();
        return (match text {
            Cow::Borrowed(text) => text[..len].into(),
            Cow::Owned(mut text) => {
                text.truncate(len);
                text.into_boxed_str()
            }
        }, cut);
    }
    let mut out = String::with_capacity((spaces + text.len()).min(limit));
    out.extend(std::iter::repeat_n(' ', spaces.min(limit)));
    let mut edges = links.iter_mut().flat_map(|link| [&mut link.label.start, &mut link.label.end]).peekable();
    if spaces > limit {
        for edge in edges {
            *edge = out.len();
        }
        return (out.into(), true);
    }
    let mut column = spaces;
    for (at, c) in text.char_indices() {
        while edges.peek().is_some_and(|edge| **edge == at) {
            *edges.next().unwrap() = out.len();
        }
        let (c, count) = match c {
            '\t' => (' ', 4 - column % 4),
            '\u{2028}' | '\u{2029}' if kind == NoteKind::Code => ('�', 1),
            '\u{2028}' | '\u{2029}' => (' ', 1),
            _ => (c, 1),
        };
        if out.len() + count * c.len_utf8() > limit {
            let prefix = before_last_cluster(&out);
            for edge in edges {
                *edge = prefix.len();
            }
            return (prefix.into(), true);
        }
        column += count;
        out.extend(std::iter::repeat_n(c, count));
    }
    for edge in edges {
        *edge = out.len();
    }
    (out.into(), false)
}

fn break_space(c: char) -> bool {
    c.is_whitespace() && !matches!(c, '\u{a0}' | '\u{2007}' | '\u{202f}')
}

struct Unit {
    source_bytes: usize,
    painted_bytes: usize,
    width: f32,
    space: bool,
}

fn row_end(
    units: impl Iterator<Item = Unit>,
    room: u16,
    prose: bool,
) -> (usize, bool) {
    let mut end = 0;
    let mut used_width = 0.;
    let mut used_bytes = 0;
    let mut word_end = 0;
    let mut was_space = false;
    for unit in units {
        if unit.painted_bytes > MAX_ROW_BYTES {
            return (end, true);
        }
        let space = prose && unit.space;
        if space && !was_space && end != 0 {
            word_end = end;
        }
        if end > 0 && (used_width + unit.width > f32::from(room) + 0.01
            || used_bytes + unit.painted_bytes > MAX_ROW_BYTES)
        {
            return (if word_end > 0 { word_end } else { end }, false);
        }
        end += unit.source_bytes;
        was_space = space;
        used_width += unit.width;
        used_bytes += unit.painted_bytes;
    }
    (end, false)
}

#[derive(Clone, Copy, Default, Debug)]
struct Inset {
    quote: u16,
    list: u16,
    code: u16,
    room: u16,
    align: Align,
    /// It is in a cell of a table, and that is in the first row.
    table: bool,
    header: bool,
}

impl Inset {
    fn new(block: &Block, list: u16, width: u16) -> Self {
        let quote = (note_style::QUOTE * u16::from(block.quotes)).min(width / 5);
        let list = list.min((width - quote) / 2);
        let code = if block.kind == NoteKind::Code { note_style::CODE_INSET.min(width / 16) } else { 0 };
        Self { quote, list, code, room: width - quote - list - 2 * code, ..Self::default() }
    }

    /// How a text of `kind` is set here.
    fn style(&self, kind: NoteKind) -> Style {
        let style = Style::of(kind);
        if self.header { Style { weight: FontWeight::SEMIBOLD, ..style } } else { style }
    }
}

type InlinePart = (Range<usize>, InlineArt);

#[derive(Debug)]
struct RowLink {
    label: Range<usize>,
    url: SharedString,
    continuation: bool,
}

fn row_links<'a>(
    links: &mut Peekable<impl Iterator<Item = &'a InlineLink>>,
    start: usize,
    len: usize,
) -> Box<[RowLink]> {
    let mut visible = Vec::new();
    while let Some(link) = links.peek() {
        let end = start + len;
        if link.label.start >= end {
            break;
        }
        if start < link.label.end && let Some(url) = link.url() {
            visible.push(RowLink {
                label: link.label.start.saturating_sub(start)..(link.label.end.min(end) - start),
                url: url.clone(),
                continuation: link.label.start < start,
            });
        }
        if link.label.end > end {
            break;
        }
        links.next();
    }
    visible.into_boxed_slice()
}

#[derive(Debug)]
struct WrappedCell {
    rows: Box<[Row]>,
    left: u16,
    width: u16,
}

#[derive(Debug)]
enum Art {
    Text,
    Inline(Box<[InlinePart]>),
    Display(Arc<Formula>),
    Diagram(Arc<Diagram>),
    Table { cells: Box<[WrappedCell]>, header: bool },
    /// Where the code under it is from, or that there is more of it than the code over it. The parts of its
    /// text have a color each.
    Caption { colors: Box<[(Range<usize>, u32)]>, over: bool },
    Line(quote::Line),
    Diagnostic,
    Footer,
}

struct Rows {
    items: Vec<Row>,
    /// The block that the next rows are of.
    block: usize,
    budget: usize,
    /// The space above the next row.
    gap: u16,
    widths: Arc<Widths>,
}

impl Rows {
    fn push(&mut self, kind: NoteKind, inset: Inset, marker: Marker, text: SharedString, art: Art) -> bool {
        self.push_full(kind, inset, marker, text, art, (Box::default(), Box::default()))
    }

    fn push_full(
        &mut self, kind: NoteKind, inset: Inset, marker: Marker, text: SharedString, art: Art,
        (links, styles): (Box<[RowLink]>, Box<[StyleRun]>),
    ) -> bool {
        if self.budget == 0 {
            return false;
        }
        self.budget -= 1;
        let line = f32::from(Style::of(kind).line);
        let height = match &art {
            Art::Inline(parts) => parts.iter().filter_map(|(_, part)| part.size(inset.room))
                .map(|[_, height]| height)
                .fold(line, f32::max),
            Art::Display(formula) => formula.height() * formula.scale_to(inset.room) + 4.,
            Art::Diagram(diagram) => diagram.height() + 4.,
            Art::Caption { over: true, .. } => note_style::CAPTION_ROW,
            Art::Table { cells, .. } => cells.iter().map(|cell| height(&cell.rows)).max().unwrap_or(0).max(line as usize) as f32,
            _ => line,
        };
        let first = self::height(&self.items) + usize::from(std::mem::take(&mut self.gap));
        let slots = first..first + height.ceil() as usize;
        self.items.push(Row { text, links, styles, kind, inset, marker, slots, block: self.block, art });
        true
    }
}

/// How high `rows` are, in pixels at 100%.
pub(super) fn height(rows: &[Row]) -> usize {
    rows.last().map_or(0, |row| row.slots.end)
}

/// How much of the note is above `at` pixels from its top, in letters: the same however its text wraps.
pub(super) fn place(rows: &[Row], at: f64) -> f64 {
    let mut above = 0.;
    for row in rows {
        let part = (at - row.slots.start as f64) / row.slots.len() as f64;
        if part < 1. {
            return above + part.max(0.) * row.letters();
        }
        above += row.letters();
    }
    above
}

/// How far from the top it is that has `place` above it.
pub(super) fn row_at(rows: &[Row], mut place: f64) -> f64 {
    for row in rows {
        if place < row.letters() {
            return row.slots.start as f64 + place / row.letters() * row.slots.len() as f64;
        }
        place -= row.letters();
    }
    height(rows) as f64
}

#[derive(Debug)]
pub(super) struct Row {
    text: SharedString,
    links: Box<[RowLink]>,
    styles: Box<[StyleRun]>,
    kind: NoteKind,
    inset: Inset,
    marker: Marker,
    /// Where it is from the top of the text, in pixels at 100%.
    slots: Range<usize>,
    /// The block of the document that it shows some of.
    block: usize,
    art: Art,
}

impl Row {
    pub(super) fn is_footer(&self) -> bool {
        matches!(self.art, Art::Footer)
    }

    fn style(&self) -> Style {
        if matches!(self.art, Art::Caption { .. }) { note_style::CAPTION } else { self.inset.style(self.kind) }
    }

    /// How many letters it has, and one for a row without.
    fn letters(&self) -> f64 {
        if let Art::Table { cells, .. } = &self.art {
            return cells.iter().flat_map(|cell| &cell.rows).map(Self::letters).sum();
        }
        self.text.bytes().filter(|byte| !byte.is_ascii_whitespace()).count().max(1) as f64
    }

    /// The byte of its text that is nearest to `x` from its left.
    fn index_at(&self, x: f32, window: &Window) -> usize {
        let style = self.inset.style(self.kind);
        let parts: &[InlinePart] = if let Art::Inline(parts) = &self.art { parts } else { &[] };
        // Each stretch in one font, or one formula, with where it ends from the left.
        let mut stretches = Vec::new();
        let (mut at, mut left) = (0, 0.);
        while at < self.text.len() {
            let part = parts.iter().find(|(range, _)| range.end > at);
            let marked = self.styles.iter().find(|run| run.at.end > at);
            let next = |range: Option<&Range<usize>>| range.map_or(self.text.len(), |range| if range.start > at { range.start } else { range.end });
            let end = next(part.map(|(range, _)| range)).min(next(marked.map(|run| &run.at))).min(self.text.len());
            let part = part.filter(|(range, _)| range.start <= at);
            let layout = if let Some((range, art)) = part && let Some([width, _]) = art.size(self.inset.room) {
                left += width;
                stretches.push((at, range.end, left, None));
                at = range.end;
                continue;
            } else {
                let marks = marked.filter(|run| run.at.start <= at).map_or(0, |run| run.style);
                let mono = self.kind == NoteKind::Code || marks & CODE != 0 || part.is_some();
                let mut font = gpui::font(if mono { settings::mono() } else { settings::ui_font() });
                font.weight = if marks & BOLD != 0 { FontWeight::SEMIBOLD } else { style.weight };
                if marks & ITALIC != 0 {
                    font.style = gpui::FontStyle::Italic;
                }
                let run = gpui::TextRun {
                    len: end - at, font, color: rgb(INK).into(), background_color: None, underline: None, strikethrough: None,
                };
                window.text_system().layout_line(&self.text[at..end], gpui::px(if mono && self.kind != NoteKind::Code { style.code() } else { style.size }), &[run], None)
            };
            left += f32::from(layout.width);
            stretches.push((at, end, left, Some(layout)));
            at = end;
        }
        let spare = (f32::from(self.inset.room) - left).max(0.);
        let x = x - f32::from(self.inset.quote + self.inset.list + self.inset.code) - match self.inset.align {
            Align::Left => 0.,
            Align::Center => spare / 2.,
            Align::Right => spare,
        };
        let Some((start, _, end, layout)) = stretches.iter().find(|&&(.., end, _)| x < end) else { return self.text.len() };
        layout.as_ref().map_or(*start, |layout| start + layout.closest_index_for_x(gpui::px(x - end) + layout.width))
    }

    /// Draws the row `inset` from the left of what holds it, and `width` wide or, if that is 0, to as far from
    /// the right, below the first `first` pixels of the text.
    fn paint(
        &self, first: usize, last: usize, first_row: bool, [inset, width]: [f32; 2], zoom: f32, scope: Option<(&str, bool, &Context<Viewer>)>,
    ) -> Div {
        let px = |length: f32| px(length * zoom);
        let style = self.style();
        let line = f32::from(style.line);
        let left = self.inset.quote + self.inset.list;
        let mut row = div().absolute().left(px(inset)).top(px(self.slots.start as f32 - first as f32)).h(px(self.slots.len() as f32))
            .line_height(px(line)).text_size(px(style.size)).font_weight(style.weight)
            .text_color(rgb(if self.inset.quote > 0 || self.is_footer() { MUTED } else { INK }));
        row = if width > 0. { row.w(px(width)) } else { row.right(px(inset)) };
        if self.marker.len > 0 {
            let mark = |side: f32, end: f32| div().absolute().left(px(f32::from(left) - end - side)).top(px((line - side) / 2.)).size(px(side));
            let mut end = 8.;
            if let Some(checked) = self.marker.task {
                let task = mark(14., end).rounded(px(3.5)).flex().items_center().justify_center();
                row = row.child(if checked {
                    task.bg(rgb(ACCENT)).child(icons::CHECK.draw(px(14.), BOARD))
                } else {
                    task.border_1().border_color(rgb(OUTLINE))
                });
                end = 26.;
            }
            if self.marker.len > 1 {
                let number = SharedString::from(self.marker.text());
                row = row.child(div().absolute().right_0().left(px(f32::from(left) - end - 80.)).w(px(82.)).text_right()
                    .font_features(FIGURES.clone()).text_color(rgb(MUTED)).child(ZoomText::new(number, zoom)));
            } else if self.marker.task.is_none() {
                row = row.child(mark(5., 9.).rounded_full().bg(rgb(MUTED)));
            }
        }
        let content = div().ml(px(f32::from(left))).h_full();
        match &self.art {
            Art::Display(formula) => {
                let scale = formula.scale_to(self.inset.room);
                return row.child(content.flex().items_center().justify_center().child(formula.paint(scale * zoom)));
            }
            Art::Diagram(diagram) => {
                return row.child(content.flex().items_center().justify_center().child(diagram.paint(zoom)));
            }
            Art::Caption { colors, over } => {
                let source = SharedString::from(scope.map_or("", |(source, ..)| source));
                let content = content.id((source.clone(), self.slots.start)).px(px(f32::from(self.inset.code))).whitespace_nowrap().overflow_hidden();
                return row.child(content.child(div().h(px(line)).flex().children(colors.iter().map(|(range, color)| {
                    let text = SharedString::from(&self.text[range.clone()]);
                    let part = div().flex_none().text_color(rgb(*color)).child(ZoomText::new(text.clone(), zoom));
                    match (self.links.iter().find(|link| link.label == *range), scope) {
                        (Some(link), Some((_, selected, cx))) => paint_link(link, text, part, source.clone(), selected, cx).into_any_element(),
                        _ => part.into_any_element(),
                    }
                }))).when(*over, |content| content.child(
                    div().absolute().left_0().right_0().bottom(px(2.)).h(gpui::px(1.)).bg(rgb(HAIRLINE)),
                )));
            }
            Art::Line(look) => {
                let highlights = look.colors(&self.text).into_iter()
                    .map(|(range, color)| (range, HighlightStyle::color(rgb(color).into()))).collect();
                return row.child(content.px(px(f32::from(self.inset.code))).whitespace_nowrap().overflow_hidden()
                    .font_family(settings::mono()).child(ZoomText::new(self.text.clone(), zoom).highlights(highlights)));
            }
            Art::Diagnostic => {
                return row.child(content.flex().items_center().child(
                    div().rounded(px(4.)).px(px(5.)).bg(rgb(PANEL)).text_color(rgb(MUTED))
                        .text_size(px(11.)).truncate().child(ZoomText::new(self.text.clone(), zoom)),
                ));
            }
            Art::Table { cells, header } => {
                let local_first = first.saturating_sub(self.slots.start);
                let local_last = last.saturating_sub(self.slots.start);
                let end = cells.last().map_or(0, |cell| cell.left + cell.width) + note_style::TABLE_INSET;
                let table = content.id((SharedString::from(scope.map_or("", |(source, ..)| source)), self.slots.start)).relative()
                    .font_features(FIGURES.clone())
                    // In the space below the first row.
                    .children(header.then(|| {
                        div().absolute().left_0().bottom(px(-1.)).w(px(f32::from(end))).h(gpui::px(1.)).bg(rgb(HAIRLINE))
                    }));
                return row.child(table.children(cells.iter().enumerate().map(|(column, cell)| {
                    let start = cell.rows.partition_point(|row| row.slots.end <= local_first);
                    div().id(("note-column", column)).absolute().top_0().left(px(f32::from(cell.left))).w(px(f32::from(cell.width))).h_full()
                        .children(cell.rows[start..].iter().take_while(|row| row.slots.start < local_last)
                            .enumerate().map(|(index, row)| row.paint(
                                0, local_last, index == 0 && first_row, [0., f32::from(cell.width)], zoom, scope,
                            )))
                })));
            }
            _ => {}
        }
        if self.kind == NoteKind::Rule {
            return row.child(
                content
                    .flex()
                    .items_center()
                    .child(div().w_full().h(px(1.)).bg(rgb(HAIRLINE))),
            );
        }
        let mut content = content.whitespace_nowrap().overflow_hidden();
        if self.kind == NoteKind::Code {
            content = content.px(px(f32::from(self.inset.code))).font_family(settings::mono());
        } else if self.is_footer() {
            content = content.truncate();
        }
        content = match self.inset.align {
            Align::Left => content,
            Align::Center => content.text_center().justify_center(),
            Align::Right => content.text_right().justify_end(),
        };
        let mut parts = match &self.art {
            Art::Inline(parts) => parts.as_ref(),
            _ => &[],
        };
        if let Some((source, selected, cx)) = scope.filter(|_| !self.links.is_empty()) {
            let source = SharedString::from(source);
            let mut content = content.id((source.clone(), self.slots.start)).flex().items_center();
            let mut end = 0;
            for link in &self.links {
                if end < link.label.start {
                    content = content.child(self.paint_inline(end..link.label.start, &mut parts, zoom));
                }
                end = link.label.end;
                let label = SharedString::from(&self.text[link.label.clone()]);
                let first_style = self.styles.partition_point(|style| style.at.end <= link.label.start);
                let body = (parts.first().is_some_and(|(range, _)| range.start < end)
                    || self.styles.get(first_style).is_some_and(|style| style.at.start < end))
                    .then(|| self.paint_inline(link.label.clone(), &mut parts, zoom));
                let body = body.unwrap_or_else(|| div().child(ZoomText::new(label.clone(), zoom)));
                content = content.child(paint_link(link, label, body, source.clone(), selected && (first_row || !link.continuation), cx));
            }
            if end < self.text.len() {
                content = content.child(self.paint_inline(end..self.text.len(), &mut parts, zoom));
            }
            row.child(content)
        } else if parts.is_empty() && self.styles.is_empty() {
            row.child(content.child(ZoomText::new(self.text.clone(), zoom)))
        } else {
            row.child(content.flex().child(self.paint_inline(0..self.text.len(), &mut parts, zoom)))
        }
    }

    /// Draws the row in the picture of its tile, with its left top at `x` and `y`, as `paint` nests it.
    fn draw_small(&self, at: [f64; 2], scale: f64, pen: &mut Pen<'_>) {
        pen.within(at, |pen| self.draw_in(at, scale, pen));
    }

    fn draw_in(&self, [x, y]: [f64; 2], scale: f64, pen: &mut Pen<'_>) {
        let px = |length: u16| f64::from(length) * scale;
        let set = self.style();
        let line = px(set.line);
        let height = self.slots.len() as f64 * scale;
        let left = self.inset.quote + self.inset.list;
        let small = pen.style(false, FontWeight::NORMAL, [f64::from(set.size) * scale, line], MUTED);
        if self.marker.len > 0 {
            let mark = |side: f64, end: f64| {
                Frame { x: x + px(left) - (end + side) * scale, y: y + (line - side * scale) / 2., w: side * scale, h: side * scale }
            };
            let mut end = 8.;
            if let Some(checked) = self.marker.task {
                let task = mark(14., end);
                if checked {
                    pen.rounded(task, 3.5 * scale, ACCENT, None);
                    pen.icon(&mut task.x.clone(), [task.y, task.h], icons::CHECK, task.h, BOARD);
                } else {
                    pen.rounded(task, 3.5 * scale, TILE, Some(OUTLINE));
                }
                end = 26.;
            }
            if self.marker.len > 1 {
                let text = SharedString::from(self.marker.text().to_owned());
                let run = (text.len(), small.font, small.color);
                pen.runs(text, vec![run], small, [x + px(left) - (end + 78.) * scale, y], 80. * scale, 1, 1.);
            } else if self.marker.task.is_none() {
                pen.rounded(mark(5., 9.), 2.5 * scale, MUTED, None);
            }
        }
        let x = x + px(left);
        let room = px(self.inset.room + 2 * self.inset.code);
        let area = Frame { x, y, w: room, h: height };
        let point = pen.point();
        let parts = |colors: &[(Range<usize>, u32)], mono: bool, pen: &mut Pen<'_>| {
            let style = pen.style(mono, set.weight, [f64::from(set.size) * scale, line], INK);
            let runs = colors.iter().map(|(range, color)| (range.len(), style.font, *color)).collect();
            pen.runs(self.text.clone(), runs, style, [x + px(self.inset.code), y], px(self.inset.room) + 1., 1, 0.);
        };
        match &self.art {
            Art::Display(formula) => {
                let part = f64::from(formula.scale_to(self.inset.room)) * scale;
                let [w, h] = [formula.width(), formula.height()].map(|side| f64::from(side) * part);
                return formula.draw_small([x + (room - w) / 2., y + (height - h) / 2.], part, pen);
            }
            Art::Caption { colors, over } => {
                if *over {
                    pen.fill(Frame { y: y + height - 2. * scale - point, h: point, ..area }, HAIRLINE);
                }
                return parts(colors, false, pen);
            }
            Art::Line(look) => return parts(&look.colors(&self.text), true, pen),
            Art::Diagnostic => {
                pen.rounded(area, 4. * scale, PANEL, None);
                let run = (self.text.len(), small.font, small.color);
                pen.runs(self.text.clone(), vec![run], small, [x, y + (height - line) / 2.], room, 1, 0.5);
                return;
            }
            // It is in the middle of all the room there is, and other rows only take what their text needs.
            Art::Diagram(diagram) => {
                let w = pen.right() - pen.whole(note_style::SIDE) - x;
                return diagram.draw_small(Frame { w, ..area }, scale, pen);
            }
            Art::Table { cells, header } => {
                for cell in cells {
                    let left = x + px(cell.left);
                    pen.within([left, y], |pen| for row in &cell.rows {
                        row.draw_small([left, y + row.slots.start as f64 * scale], scale, pen);
                    });
                }
                if let Some(cell) = cells.last().filter(|_| *header) {
                    pen.fill(Frame { y: y + height, w: px(cell.left + cell.width + note_style::TABLE_INSET), h: point, ..area }, HAIRLINE);
                }
                return;
            }
            _ => {}
        }
        if self.kind == NoteKind::Rule {
            return pen.fill(Frame { y: y + (height - point) / 2., h: point, ..area }, HAIRLINE);
        }
        let code = self.kind == NoteKind::Code;
        let color = if self.inset.quote > 0 { MUTED } else { INK };
        let style = pen.style(code, set.weight, [f64::from(set.size) * scale, line], color);
        let formulas = if let Art::Inline(parts) = &self.art { parts.as_ref() } else { &[] };
        // Each stretch of one look, or formula, and how wide it is.
        let mut stretches = Vec::new();
        let mut at = 0;
        while at < self.text.len() {
            let part = formulas.iter().find(|(range, _)| range.end > at);
            if let Some((range, art)) = part.filter(|(range, _)| range.start <= at)
                && let Some([width, _]) = art.size(self.inset.room)
            {
                stretches.push((f64::from(width) * scale, Err(art)));
                at = range.end;
                continue;
            }
            let marked = self.styles.iter().find(|style| style.at.end > at);
            let link = self.links.iter().find(|link| link.label.end > at);
            // Up to where the look ends, or the next one begins.
            let end = [marked.map(|style| &style.at), link.map(|link| &link.label), part.map(|(range, _)| range)].into_iter().flatten()
                .map(|range| if range.start > at { range.start } else { range.end })
                .min().unwrap_or(self.text.len());
            let marks = marked.filter(|style| style.at.start <= at).map_or(0, |style| style.style);
            // A formula that is not drawn shows as its source.
            let marks = if part.is_some_and(|(range, _)| range.start <= at) { marks | CODE } else { marks };
            let mut look = style;
            if marks != 0 {
                let weight = if marks & BOLD != 0 { FontWeight::SEMIBOLD } else { set.weight };
                look.font = pen.font(code || marks & CODE != 0, weight, marks & ITALIC != 0);
            }
            if marks & CODE != 0 {
                look.size = f64::from(set.code()) * scale;
            }
            if link.is_some_and(|link| link.label.start <= at) {
                look.color = ACCENT;
            }
            let text = SharedString::from(self.text[at..end].to_owned());
            stretches.push((pen.width(&text, look), Ok((text, look, marks & CODE != 0))));
            at = end;
        }
        let lead = match self.inset.align { Align::Left => 0., Align::Center => 0.5, Align::Right => 1. };
        let spare = px(self.inset.room) - stretches.iter().map(|(width, _)| width).sum::<f64>();
        let mut left = x + px(self.inset.code) + spare.max(0.) * lead;
        let top = y + (height - line) / 2.;
        pen.within([x, y], |pen| for (width, what) in stretches {
            match what {
                Ok((text, look, band)) => {
                    if band {
                        pen.rounded(Frame { x: left, y: top, w: width, h: line }, 3. * scale, RAISED, None);
                    }
                    let run = (text.len(), look.font, look.color);
                    pen.runs(text, vec![run], look, [left, top], width + 1., 1, 0.);
                }
                Err(InlineArt::Math(Some(formula))) => {
                    let part = f64::from(formula.scale_to(self.inset.room)) * scale;
                    let down = (height - f64::from(formula.height()) * part) / 2. + f64::from(formula.baseline()) * part;
                    formula.draw_small([left, y + down], part, pen);
                }
                Err(InlineArt::Image(picture)) => {
                    let h = f64::from(picture.fitted(self.inset.room)[1]) * scale;
                    pen.image(picture.image.clone(), Frame { x: left, y: y + (height - h) / 2., w: width, h }, f32::INFINITY);
                }
                Err(InlineArt::Math(None)) => unreachable!(),
            }
            left += width;
        });
    }

    fn paint_inline(&self, range: Range<usize>, parts: &mut &[InlinePart], zoom: f32) -> Div {
        let mut end = range.start;
        let mut content = div().flex_none().flex().items_center();
        while let Some(((part, art), rest)) = parts.split_first().filter(|((part, _), _)| part.start < range.end) {
            if end < part.start {
                content = self.paint_styled(content, end..part.start, zoom);
            }
            content = content.child(match art {
                InlineArt::Math(Some(formula)) => {
                    let scale = formula.scale_to(self.inset.room) * zoom;
                    formula.paint(scale).relative().top(px(formula.baseline() * scale))
                }
                InlineArt::Math(None) => {
                    div().flex_none().font_family(settings::mono()).text_size(px(self.inset.style(self.kind).code() * zoom)).font_weight(FontWeight::NORMAL)
                        .child(ZoomText::new(&self.text[part.clone()], zoom))
                }
                InlineArt::Image(picture) => {
                    let [width, height] = picture.fitted(self.inset.room).map(|length| px(length * zoom));
                    div().flex_none().w(width).h(height)
                        .child(gpui::img(picture.image.clone()).size_full().role(Role::Image)
                            .aria_label(SharedString::from(&self.text[part.clone()])))
                }
            });
            end = part.end;
            *parts = rest;
        }
        if end < range.end {
            content = self.paint_styled(content, end..range.end, zoom);
        }
        content
    }

    fn paint_styled(&self, mut content: Div, range: Range<usize>, zoom: f32) -> Div {
        let mut start = range.start;
        let first = self.styles.partition_point(|style| style.at.end <= start);
        let plain = |range: Range<usize>| div().flex_none().child(ZoomText::new(&self.text[range], zoom));
        for run in self.styles[first..].iter().take_while(|run| run.at.start < range.end) {
            if start < run.at.start {
                content = content.child(plain(start..run.at.start));
                start = run.at.start;
            }
            let end = run.at.end.min(range.end);
            let mut span = plain(start..end);
            if run.style & rich::CODE != 0 {
                span = span.font_family(settings::mono()).text_size(px(self.inset.style(self.kind).code() * zoom)).rounded(px(3. * zoom)).bg(rgb(RAISED));
            }
            if run.style & rich::BOLD != 0 {
                span = span.font_weight(FontWeight::SEMIBOLD);
            }
            if run.style & rich::ITALIC != 0 {
                span = span.italic();
            }
            if run.style & rich::STRIKE != 0 {
                span = span.line_through();
            }
            content = content.child(span);
            start = end;
        }
        if start < range.end {
            content = content.child(plain(start..range.end));
        }
        content
    }
}

fn over_note(viewer: &Viewer, source: &str, at: Point<Pixels>, window: &Window) -> bool {
    viewer.content_hit(source, at, window)
}

fn activate_link(viewer: &mut Viewer, source: &str, target: &str, elsewhere: bool, window: &mut Window, cx: &mut Context<Viewer>) {
    if target.starts_with("easl:") {
        viewer.open_note_link(source, target, window, cx);
    } else {
        viewer.open_note_content_link(source, target, elsewhere, window, cx);
    }
}

fn paint_link(
    link: &RowLink,
    label: SharedString,
    body: Div,
    source: SharedString,
    tab_stop: bool,
    cx: &Context<Viewer>,
) -> impl IntoElement {
    div()
        .id(("note-link", link.label.start))
        .tab_index(0)
        .tab_stop(tab_stop)
        .role(Role::Link)
        .aria_label(label)
        .flex_none()
        .cursor_pointer()
        .text_color(rgb(ACCENT))
        // An accent without a hue does not tell a link from the text around it.
        .when(is_gray(resolve(ACCENT)), |link| link.underline())
        .hover(|style| style.underline())
        .focus_visible(|style| style.bg(rgb(HIGHLIGHT)))
        .child(body)
        .on_mouse_down(MouseButton::Left, cx.listener({
            let source = source.clone();
            move |viewer, event: &MouseDownEvent, window, cx| {
                if !event.modifiers.shift && over_note(viewer, &source, event.position, window) {
                    cx.stop_propagation();
                }
            }
        }))
        .on_click(cx.listener({
            let source = source.clone();
            let url = link.url.clone();
            move |viewer, event: &ClickEvent, window, cx| {
                if let ClickEvent::Mouse(event) = event
                    && event.down.click_count == 1
                    && !event.down.modifiers.shift
                    && over_note(viewer, &source, event.down.position, window)
                    && over_note(viewer, &source, event.up.position, window)
                {
                    cx.stop_propagation();
                    activate_link(viewer, &source, &url, event.down.modifiers.alt, window, cx);
                }
            }
        }))
        .on_key_down(cx.listener({
            let url = link.url.clone();
            move |viewer, event: &KeyDownEvent, window, cx| {
                cx.stop_propagation();
                let Some((held, key_id)) = viewer.held(event) else { return };
                if held && viewer.repeat_tile_step_key(event, &key_id, true, window, cx) {
                    return;
                }
                if viewer.default_tile_step_key(event, held, key_id, true, window, cx) {
                    return;
                }
                let key = &event.keystroke;
                if viewer.answering.held(key, held) || viewer.board_tab(key, false, window, cx)
                    || key.modifiers.modified()
                {
                    return;
                }
                match key.key.as_str() {
                    "escape" => {
                        viewer.latch_key();
                        viewer.keyboard.focus(window, cx);
                    }
                    "enter" if viewer.tool == Tool::Select && viewer.drag.is_none() && !viewer.space_down
                        && !viewer.drawer && !viewer.dialogs().into_iter().any(|open| open)
                        && viewer.terminals.typing().is_none() && !viewer.browsers.typing(viewer.selection.single())
                        && matches!(viewer.answering.keys(), Keys::Browse) =>
                    {
                        viewer.latch_key();
                        activate_link(viewer, &source, &url, false, window, cx);
                    }
                    _ => {}
                }
            }
        }))
}

/// The top that shows the end of `rows` where `visible` pixels of them show, with the space below it.
pub(super) fn last_top(rows: &[Row], visible: usize) -> usize {
    let total = height(rows);
    if total > visible { total + note_style::TOP as usize - visible } else { 0 }
}

/// What is drawn behind `rows`, or beside them, over more than one: the band of a block of code or of the
/// head of a table, and the bars of a quotation. Each with its color and corners.
fn bands(rows: &[Row]) -> Vec<(Frame, u32, f32)> {
    let mut bands: Vec<(Frame, u32, f32)> = Vec::new();
    for level in 0..3 {
        for run in rows.split(|row| row.inset.quote <= note_style::QUOTE * level).filter(|run| !run.is_empty()) {
            let (top, end) = (run[0].slots.start as f64, run[run.len() - 1].slots.end as f64);
            let x = f64::from(note_style::QUOTE * level) + 2.;
            bands.push((Frame { x, y: top, w: 3., h: end - top }, OUTLINE, 1.5));
        }
    }
    for row in rows {
        if let Art::Table { cells, header: true } = &row.art
            && let Some(cell) = cells.last()
        {
            let (x, w) = (f64::from(row.inset.quote + row.inset.list), f64::from(cell.left + cell.width + note_style::TABLE_INSET));
            bands.push((Frame { x, y: row.slots.start as f64, w, h: row.slots.len() as f64 }, RAISED, 3.));
        }
    }
    let code = |row: &Row| row.kind == NoteKind::Code && matches!(row.art, Art::Text | Art::Caption { .. } | Art::Line(_));
    for run in rows.chunk_by(|a, b| code(a) && code(b) && a.slots.end == b.slots.start).filter(|run| code(&run[0])) {
        let inset = run[0].inset;
        let band = f64::from(note_style::CODE_BAND);
        let (top, end) = (run[0].slots.start as f64 - band, run[run.len() - 1].slots.end as f64 + band);
        let frame = Frame { x: f64::from(inset.quote + inset.list), y: top, w: f64::from(inset.room + 2 * inset.code), h: end - top };
        bands.push((frame, PANEL, 4.));
        for (run, sign) in quote::signs(run) {
            let (top, end) = (run[0].slots.start as f64, run[run.len() - 1].slots.end as f64);
            let surface = if sign == b'+' { ADDED_SURFACE } else { REMOVED_SURFACE };
            bands.push((Frame { y: top, h: end - top, ..frame }, surface, 0.));
        }
    }
    bands
}

/// The part of `rows` that shows where `first` pixels of them are above the top and `visible` below it.
fn shown(rows: &[Row], first: usize, visible: usize) -> &[Row] {
    let band = note_style::CODE_BAND as usize;
    let start = rows.partition_point(|row| row.slots.end + band <= first);
    let end = rows.partition_point(|row| row.slots.start < first + visible + band);
    &rows[start..end.max(start)]
}

/// Draws the `visible` pixels of `rows` from `first` on in the picture of a tile, from `x` and `y` on, with
/// text `scale` times as large as at 100%.
pub(super) fn draw_small(rows: &[Row], first: usize, visible: usize, at: [f64; 2], scale: f64, pen: &mut Pen<'_>) {
    let most = last_top(rows, visible);
    let first = first.min(most);
    let rows = shown(rows, first, visible);
    let x = at[0] + note_style::SIDE;
    let down = |row: f64| at[1] + (row - first as f64) * scale;
    pen.within(at, |pen| {
        for (band, color, corner) in bands(rows) {
            let frame = Frame { x: x + band.x * scale, y: down(band.y), w: band.w * scale, h: band.h * scale };
            pen.rounded(frame, f64::from(corner) * scale, color, None);
        }
        for row in rows {
            row.draw_small([x, down(row.slots.start as f64)], scale, pen);
        }
        if most > 0 {
            let height = visible as f64 * scale;
            let thumb = height * visible as f64 / (most + visible) as f64;
            pen.thumb(at[1] + (height - thumb) * first as f64 / most as f64, thumb);
        }
    });
}

/// The `visible` pixels of `rows` from `first` on, `height` px high in all on screen, on a tile drawn at the
/// zoom `tile`, with text `zoom` times as large as at 100%.
pub(super) fn paint(
    rows: &[Row], first: usize, visible: usize, height: f64, [tile, zoom]: [f32; 2], bar: bool,
    scope: Option<(&str, bool, &Context<Viewer>)>,
) -> Div {
    let most = last_top(rows, visible);
    let first = first.min(most);
    // The note's content zoom leaves the space beside the text as it is.
    let side = note_style::SIDE as f32 * tile / zoom;
    let part = shown(rows, first, visible);
    let body = div().relative().h(pixels(height)).overflow_hidden()
        .children(bands(part).into_iter().map(|(band, color, corner)| {
            let px = |length: f64| pixels(length * f64::from(zoom));
            div().absolute().left(px(band.x + f64::from(side))).top(px(band.y - first as f64)).w(px(band.w)).h(px(band.h))
                .rounded(px(f64::from(corner))).bg(rgb(color))
        }))
        .children(part.iter().enumerate().map(|(index, row)| row.paint(first, first + visible, index == 0, [side, 0.], zoom, scope)));
    if !bar || most == 0 || height < 6. {
        return body;
    }
    let px = |length: f32| px(length * tile);
    let thumb = (height * visible as f64 / (most + visible) as f64).clamp(6., height);
    let top = (height - thumb) * first as f64 / most as f64;
    body.child(
        div()
            .absolute()
            .right(px(3.))
            .top(pixels(top))
            .w(px(2.))
            .h(pixels(thumb))
            .rounded(px(1.))
            .bg(rgb(OUTLINE)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_detail_keeps_the_last_line_of_an_8192_byte_description() {
        let detail = format!("{}LAST-LINE-8192", "x\n".repeat(4089));
        assert_eq!(detail.len(), 8192);
        let rows = Document::graph_detail(&detail).wrap(300);
        assert_eq!(rows.last().unwrap().text.as_ref(), "LAST-LINE-8192");
    }

    #[test]
    fn math_uses_inline_and_display_space_without_changing_literal_or_broken_source() {
        let markdown = concat!(
            "Euler $e^{i\\pi}+1=0$ and $a\\$b$ and `$x^2$`.\n\n",
            "$$\n\\sum_{i=1}^{n} i=\\frac{n(n+1)}{2}\n$$\n\n",
            "```text\n$foo$ and $$bar$$ and \\$literal\\$\n```\n\n",
            "Broken $\\notarealcommand{x\\$y}$ and escaped \\$x\\$ stay prose.",
        );
        let rows = Document::new(markdown).wrap(640);
        assert!(matches!(&rows[0].art, Art::Inline(parts) if parts.len() == 2
            && parts.iter().all(|(_, art)| matches!(art, InlineArt::Math(Some(_))))
            && &rows[0].text[parts[1].0.clone()] == r"$a\$b$"));
        let display = rows.iter().find(|row| matches!(row.art, Art::Display(_))).unwrap();
        assert!(display.slots.len() > 1);
        assert!(rows.iter().any(|row| row.text == "$foo$ and $$bar$$ and \\$literal\\$"
            && row.kind == NoteKind::Code));
        let broken = rows.last().unwrap();
        assert_eq!(broken.text.as_ref(), r"Broken $\notarealcommand{x\$y}$ and escaped $x$ stay prose.");
        assert!(matches!(&broken.art, Art::Inline(parts) if parts.len() == 1
            && matches!(parts[0].1, InlineArt::Math(None))
            && &broken.text[parts[0].0.clone()] == r"$\notarealcommand{x\$y}$"));
    }

    #[test]
    fn a_row_holds_all_of_a_formula_with_subscripts() {
        let rows = Document::new(r"The buyer pays $T=(1-d)\sum_i p_i q_i$ with").wrap(640);
        let [row] = rows.as_slice() else { panic!("{rows:?}") };
        let Art::Inline(parts) = &row.art else { panic!("{row:?}") };
        let InlineArt::Math(Some(formula)) = &parts[0].1 else { panic!("not a formula") };
        let (height, tall) = (row.slots.len() as f32, formula.height());
        let top = (height - tall) / 2. + formula.baseline();
        assert!(top >= 0. && top + tall <= height, "{tall} at {top} in {height}");
    }

    #[test]
    fn only_a_standalone_display_formula_is_centered() {
        let doc = Document::new("See $$E=mc^2$$ today.\n\n$$ x \\$ y $$  ");
        for width in [32, 640] {
            let rows = doc.wrap(width);
            let (last, mixed) = rows.split_last().unwrap();
            assert!(matches!(last.art, Art::Display(_)));
            assert!(mixed.iter().all(|row| !matches!(row.art, Art::Display(_))));
            assert!(mixed.iter().any(|row| matches!(&row.art, Art::Inline(parts)
                if parts.len() == 1 && matches!(parts[0].1, InlineArt::Math(Some(_))) && &row.text[parts[0].0.clone()] == "$$E=mc^2$$")));
            if width == 640 {
                assert_eq!(mixed[0].text.as_ref(), "See $$E=mc^2$$ today.");
            }
        }
    }

    #[test]
    fn a_multiline_display_formula_inside_prose_keeps_the_surrounding_text_inline() {
        let raw = "See $$x +\ny$$ today.";
        let rows = Document::new(raw).wrap(640);
        let [row] = rows.as_slice() else { panic!("{rows:?}") };
        assert_eq!(row.text.as_ref(), raw);
        assert!(matches!(&row.art, Art::Inline(parts) if parts.len() == 1 && matches!(parts[0].1, InlineArt::Math(Some(_)))
            && &row.text[parts[0].0.clone()] == "$$x +\ny$$"));
    }

    #[test]
    fn long_mixed_display_math_uses_the_parser_limit_not_the_painted_text_limit() {
        for body_bytes in [1022, 2048] {
            let span = format!("$$x{}y$$", " ".repeat(body_bytes - 2));
            let raw = format!("See {span} today.");
            let rows = Document::new(&raw).wrap(640);
            let [row] = rows.as_slice() else { panic!("mixed display math wrapped: {rows:?}") };
            assert_eq!(row.text.as_ref(), raw);
            assert!(matches!(&row.art, Art::Inline(parts)
                if matches!(parts.as_ref(), [(range, InlineArt::Math(Some(_)))] if row.text[range.clone()] == span)));
        }

        let span = format!("$$x{}y$$", " ".repeat(2047));
        let doc = Document::new(&format!("See {span} today."));
        for width in [640, u16::MAX] {
            let rows = doc.wrap(width);
            let mut source = String::new();
            for row in &rows {
                assert!(!row.is_footer() && row.text.len() <= MAX_ROW_BYTES);
                match &row.art {
                    Art::Text => {}
                    Art::Inline(parts) => {
                        let [(range, InlineArt::Math(None))] = parts.as_ref() else { panic!("not literal math: {row:?}") };
                        source.push_str(&row.text[range.clone()]);
                    }
                    art => panic!("not literal math: {art:?}"),
                }
            }
            assert_eq!(source, span);
        }
    }

    #[test]
    fn painted_text_budget_counts_both_sides_of_an_atomic_formula() {
        let span = format!("$$x{}y$$", " ".repeat(1020));
        let a = "a".repeat(600);
        let b = "b".repeat(600);
        let rows = Document::new(&format!("{a}{span}{b}")).wrap(u16::MAX);
        let [first, second] = rows.as_slice() else { panic!("{rows:?}") };
        assert_eq!(first.text.as_ref(), format!("{a}{span}{}", &b[..424]));
        assert!(matches!(&first.art, Art::Inline(parts)
            if matches!(parts.as_ref(), [(range, InlineArt::Math(Some(_)))] if first.text[range.clone()] == span)));
        assert_eq!(second.text.as_ref(), &b[424..]);
    }

    #[test]
    fn note_links_keep_their_labels_across_mermaid_and_math() {
        let doc = Document::new(concat!(
            "[Before](easl:key/before)\n",
            "```mermaid\ngraph TD\nA --> B\n```\n",
            "Cost: \\$5 and $$x+y$$.\n",
            "[Open $z$ for \\$2](easl:key/after)",
        ));
        assert_eq!(doc.diagrams(640).count(), 1);
        let rows = doc.wrap(640);
        assert_eq!(linked_text(&rows), [("Before", "easl:key/before"), ("Open $z$ for $2", "easl:key/after")]);
        let row = rows.last().unwrap();
        assert!(matches!(&row.art, Art::Inline(parts)
            if matches!(parts.as_ref(), [(range, InlineArt::Math(Some(_)))] if &row.text[range.clone()] == "$z$")));
    }

    #[test]
    fn over_limit_display_source_wraps_in_code_font_without_losing_spaces_or_escapes() {
        let raw = format!(r"$$x{}\$y$$", "  ".repeat(1024));
        let rows = Document::new(&raw).wrap(35);
        let mut source = String::new();
        for row in &rows {
            let Art::Inline(parts) = &row.art else { panic!("not code source: {row:?}") };
            let [(range, InlineArt::Math(None))] = parts.as_ref() else { panic!("not code source: {row:?}") };
            source.push_str(&row.text[range.clone()]);
        }
        assert_eq!(source, raw);
    }

    #[test]
    fn mixed_and_multiline_code_does_not_start_math() {
        let rows = Document::new("`code\n$x$` then $y$\n\nAfter.").wrap(280);
        assert_eq!(rows[0].text.as_ref(), "code");
        assert_eq!(rows[1].text.as_ref(), "$x$ then $y$");
        assert!(rows[..2].iter().all(|row| row.styles[0].style == rich::CODE));
        assert!(matches!(&rows[1].art, Art::Inline(parts) if parts.len() == 1
            && &rows[1].text[parts[0].0.clone()] == "$y$"));
        assert_eq!(rows.last().unwrap().text.as_ref(), "After.");
    }

    #[test]
    fn exact_mermaid_fences_keep_code_visible_until_replaced() {
        let doc = Document::new(concat!(
            "````text\n```mermaid\nNot a diagram.\n```\n````\n\n",
            "```Mermaid\nStill code.\n```\n\n",
            "> ```mermaid \n> graph TD\n> First --> Second\n> ```\n\nAfter."
        ));
        let (source, width) = doc.diagrams(480).next().unwrap();
        assert_eq!(doc.diagrams(480).count(), 1);
        assert_eq!(source.as_ref(), "graph TD\nFirst --> Second\n");
        let pending = doc.wrap(480);
        assert!(pending.iter().any(|row| row.text == "First --> Second"));
        let renderer = note_mermaid::Renderer::default();
        let result = renderer.render(source, width, note_mermaid::Theme::Dark);
        assert!(result.is_ok(), "{result:?}");
        let rendered = doc.wrap_art(480, &[DiagramState::Shown(result)], &Pictures::new());
        assert!(rendered.iter().any(|row| matches!(row.art, Art::Diagram(_))));
        assert!(!rendered.iter().any(|row| row.text == "First --> Second"));
        assert!(rendered.iter().any(|row| row.text == "Still code."));
        assert_eq!(rendered.last().unwrap().text.as_ref(), "After.");
    }

    #[test]
    fn excess_and_unclosed_fences_preserve_source_without_scheduling() {
        let markdown = format!("{}{}", "```mermaid\ngraph TD\nA --> B\n```\n".repeat(21),
            "```mermaid\nBAD SOURCE");
        let doc = Document::new(&markdown);
        assert_eq!(doc.diagrams(480).count(), 20);
        let rows = doc.wrap(480);
        assert!(rows.iter().any(|row| row.text == "Mermaid diagram exceeds limits"));
        assert!(rows.iter().any(|row| row.text == "Unclosed Mermaid fence"));
        assert_eq!(rows.last().unwrap().text.as_ref(), "BAD SOURCE");
    }

    #[test]
    fn styles_keep_headings_rules_quotations_and_list_markers_distinct() {
        let doc = Document::new(concat!(
            "# First #\n## Second\n### Third\n\nOld heading\n===\n\n***\n",
            "> Quote\nquote continuation\n> > Nested\n\n+ Bullet\n1. Number\n\n#42 remains plain"
        ));
        let rows = doc.wrap(480);
        let nonblank: Vec<_> = rows
            .iter()
            .filter(|row| row.kind != NoteKind::Blank)
            .map(|row| (row.kind, row.text.as_ref(), row.marker.text(), row.inset.quote))
            .collect();
        assert_eq!(
            nonblank,
            [
                (NoteKind::Heading(1), "First", "", 0),
                (NoteKind::Heading(2), "Second", "", 0),
                (NoteKind::Heading(3), "Third", "", 0),
                (NoteKind::Heading(1), "Old heading", "", 0),
                (NoteKind::Rule, "", "", 0),
                (NoteKind::Prose, "Quote", "", 14),
                (NoteKind::Prose, "quote continuation", "", 14),
                (NoteKind::Prose, "Nested", "", 28),
                (NoteKind::Prose, "Bullet", "•", 0),
                (NoteKind::Prose, "Number", "1.", 0),
                (NoteKind::Prose, "#42 remains plain", "", 0),
            ],
        );
    }

    #[test]
    fn fenced_code_keeps_tabs_nested_indents_blank_lines_and_fence_like_text() {
        let doc = Document::new(concat!(
            "- ~~~rust\r\n  \tlet\tx = 3;  \r\n\r  ~~~ still code\r\n  ~~~~\n\n",
            "> ```\n> \t# not a heading\n>\tpartial tab\n> ```\n\nAfter"
        ));
        let rows = doc.wrap(420);
        let code: Vec<_> = rows.iter().filter(|row| row.kind == NoteKind::Code).collect();
        assert_eq!(
            code.iter().map(|row| row.text.as_ref()).collect::<Vec<_>>(),
            ["    let x = 3;  ", "", "~~~ still code", "    # not a heading", "  partial tab"],
        );
        assert_eq!(code[0].marker.text(), "•");
        assert_eq!(code[0].inset.list, code[1].inset.list);
        assert!(code[3].inset.quote > 0);
        assert_eq!(rows.last().unwrap().text.as_ref(), "After");
    }

    #[test]
    fn wrapping_code_does_not_drop_spaces_or_realign_tabs() {
        let rows = Document::new("```\n  alpha\tbeta  \n```").wrap(49);
        assert_eq!(
            rows.iter().map(|row| row.text.as_ref()).collect::<Vec<_>>(),
            ["  alph", "a beta", "  "],
        );
    }

    #[test]
    fn widths_reflow_words_and_hang_wrapped_and_indented_list_text() {
        let doc = Document::new("10. Alpha beta gamma delta\n    next line");
        let narrow = doc.wrap(75);
        assert_eq!(
            narrow.iter().map(|row| row.text.as_ref()).collect::<Vec<_>>(),
            ["Alpha", "beta", "gamma", "delta", "next", "line"],
        );
        assert_eq!(narrow[0].marker.text(), "10.");
        assert!(narrow[1..].iter().all(|row| {
            row.marker.text().is_empty() && row.inset.list == narrow[0].inset.list
        }));
        let wide = doc.wrap(280);
        assert_eq!(
            wide.iter().map(|row| row.text.as_ref()).collect::<Vec<_>>(),
            ["Alpha beta gamma delta", "next line"],
        );
    }

    #[test]
    fn link_labels_reflow_with_prose_and_keep_their_target_on_each_row() {
        let doc = Document::new("See [blue 👩‍🔬 kit](easl:key/kit%2F1) and [it](easl:object/obj_2).");
        let narrow = doc.wrap(36);
        assert_eq!(
            narrow.iter().map(|row| row.text.as_ref()).collect::<Vec<_>>(),
            ["See", "blue", "👩‍🔬 kit", "and", "it."],
        );
        assert_eq!(
            linked_text(&narrow),
            [
                ("blue", "easl:key/kit%2F1"), ("👩‍🔬 kit", "easl:key/kit%2F1"),
                ("it", "easl:object/obj_2"),
            ],
        );
        let wide = doc.wrap(400);
        assert_eq!(wide[0].text.as_ref(), "See blue 👩‍🔬 kit and it.");
        assert_eq!(linked_text(&wide), [("blue 👩‍🔬 kit", "easl:key/kit%2F1"), ("it", "easl:object/obj_2")]);
    }

    #[test]
    fn malformed_easl_destinations_stay_local_and_code_does_not_navigate() {
        let doc = Document::new(concat!(
            "``keep `[inline](easl:key/no)` literal`` [bad [key]](<easl:key/%GG> \"title\")\n",
            "`code starts\n[still code](easl:key/no)` [unsupported](easl:other/x)\n\n",
            "    [indented](easl:key/no)\n\n```\n[fenced](easl:object/no)\n```\n\n",
            r"\[escaped](easl:key/no) ![image](easl:key/no) [other](https://example.org)",
        ));
        let rows = doc.wrap(900);
        assert_eq!(linked_text(&rows), [("bad [key]", "easl:key/%GG"), ("unsupported", "easl:other/x"),
            ("other", "https://example.org")]);
        assert_eq!(rows[0].text.as_ref(), "keep `[inline](easl:key/no)` literal bad [key]");
        assert!(rows.iter().any(|row| row.text.as_ref() == "[still code](easl:key/no) unsupported"));
        assert!(rows.iter().any(|row| row.text.as_ref() == "[indented](easl:key/no)"));
        assert!(rows.iter().any(|row| row.text.as_ref() == "[fenced](easl:object/no)"));
    }

    #[test]
    fn a_setext_heading_keeps_multiline_code_literal() {
        let rows = Document::new("Heading `code\n[not a link](easl:key/no)` [link](easl:key/yes)\n---").wrap(900);
        assert_eq!(linked_text(&rows), [("link", "easl:key/yes")]);
    }

    #[test]
    fn display_normalization_does_not_change_the_url_sent_to_navigation() {
        let rows = Document::new("[a\tb](<easl:key/raw\tkey>)").wrap(240);
        assert_eq!(rows[0].text.as_ref(), "a   b");
        assert_eq!(linked_text(&rows), [("a   b", "easl:key/raw\tkey")]);
    }

    #[test]
    fn nested_styles_and_wrapped_links_keep_utf8_labels_and_raw_targets() {
        let doc = Document::new("**Read [*👩‍🔬 café handbook*](<src/main.rs:42> \"open\")** or ~~skip~~ it.");
        let rows = doc.wrap(80);
        let linked: Vec<_> = rows.iter().flat_map(|row| row.links.iter().map(move |link| {
            assert_eq!(inline_style(&row.styles, link.label.start), rich::BOLD | rich::ITALIC);
            assert_eq!(link.url.as_ref(), "src/main.rs:42");
            &row.text[link.label.clone()]
        })).collect();
        assert_eq!(linked.join(" "), "👩‍🔬 café handbook");
        let rows = doc.wrap(640);
        let row = &rows[0];
        assert_eq!(row.text.as_ref(), "Read 👩‍🔬 café handbook or skip it.");
        assert!(row.styles.iter().any(|run| run.style == rich::STRIKE && &row.text[run.at.clone()] == "skip"));
    }

    #[test]
    fn bare_links_include_code_but_ignore_images_and_math() {
        let doc = Document::new(concat!(
            r"**https://example.org/docs**, (src/main.rs:17). `src/foo(bar).rs:7 read(src/inline.rs:3)` ",
            r"![image](https://example.org/hidden) $src/math.rs:5$ \*literal*",
            "\n\n```text\n  [label](src/fenced.rs:42) src/foo[bar]{baz}=v.rs:9 std::io::File:2 12:30\n```\n",
        ));
        let rows = doc.wrap(1400);
        assert_eq!(linked_text(&rows), [
            ("https://example.org/docs", "https://example.org/docs"),
            ("src/main.rs:17", "src/main.rs:17"),
            ("src/foo(bar).rs:7", "src/foo(bar).rs:7"),
            ("src/inline.rs:3", "src/inline.rs:3"),
            ("src/fenced.rs:42", "src/fenced.rs:42"),
            ("src/foo[bar]{baz}=v.rs:9", "src/foo[bar]{baz}=v.rs:9"),
        ]);
        assert!(rows[0].styles.iter().any(|run| run.style & rich::CODE != 0
            && &rows[0].text[run.at.clone()] == "src/foo(bar).rs:7 read(src/inline.rs:3)"));
        let fence = rows.iter().find(|row| row.kind == NoteKind::Code).unwrap();
        assert_eq!(&*fence.text, "  [label](src/fenced.rs:42) src/foo[bar]{baz}=v.rs:9 std::io::File:2 12:30");
        assert!(rows[0].text.contains("*literal*"));
        assert!(linked_text(&Document::excerpt("before https://example.org/pa…").wrap(300)).is_empty());
    }

    #[test]
    fn image_and_video_paths_link_in_prose_and_inline_code_but_not_in_a_fence() {
        let rows = Document::new(concat!(
            "Saved (out/a.png), `shots/b.webp`, [the run](clips/c.mov). Not *.gif or v1.2.\n\n",
            "![Weekly revenue](e.png) and [![CI](badge.svg)](https://ci.test/)\n\n",
            "```sh\nopen d.png\n```",
        )).wrap(1200);
        assert_eq!(linked_text(&rows), [
            ("out/a.png", "out/a.png"), ("shots/b.webp", "shots/b.webp"), ("the run", "clips/c.mov"),
            ("Weekly revenue", "e.png"), ("![CI](badge.svg)", "https://ci.test/"),
        ]);
    }

    #[test]
    fn note_images_wrap_with_prose_and_in_tables_but_not_code() {
        let document = Document::new(concat!(
            "Before ![small](chart.png) after [link](https://example.org).\n\n",
            "> ![wide](wide.png)\n\n",
            "| Chart | Link |\n| --- | --- |\n| ![also small](chart.png) | [next](https://example.org) |\n\n",
            "`![literal](inline-code.png)`\n\n```text\n![literal](fenced.png)\n```\n\n",
            "![missing](missing.png)",
        ));
        assert_eq!(document.images().map(AsRef::as_ref).collect::<Vec<&str>>(), [
            "chart.png", "wide.png", "chart.png", "missing.png",
        ]);
        let fallback = document.wrap(480);
        assert!(linked_text(&fallback).contains(&("small", "chart.png")));
        let released = smol::channel::unbounded().0;
        let picture = |w, h| {
            let mut buffer = std::io::Cursor::new(Vec::new());
            image::RgbaImage::from_pixel(w, h, image::Rgba([242, 77, 35, 255]))
                .write_to(&mut buffer, image::ImageFormat::Png).unwrap();
            let (image, natural) = easl_desktop::note_bitmap(buffer.get_ref(), 480, 1., 512 * 512).unwrap();
            Arc::new(Picture { image, natural, stamp: String::new(), released: released.clone() })
        };
        let pictures = Pictures::from([("chart.png".into(), picture(8, 20)), ("wide.png".into(), picture(400, 160))]);
        let rows = document.wrap_art(480, &[], &pictures);
        let attachments = |row: &Row| -> Vec<(Range<usize>, [f32; 2])> {
            match &row.art {
                Art::Inline(parts) => parts.iter().filter_map(|(range, art)| match art {
                    InlineArt::Image(picture) => Some((range.clone(), picture.fitted(row.inset.room))),
                    _ => None,
                }).collect(),
                _ => Vec::new(),
            }
        };
        assert_eq!(rows[0].text.as_ref(), "Before small after link.");
        assert_eq!(attachments(&rows[0]), [(7..12, [8., 20.])]);
        assert_eq!(linked_text(&rows[..1]), [("link", "https://example.org")]);
        let narrow = document.wrap_art(80, &[], &pictures);
        let quote = narrow.iter().find(|row| row.text.as_ref() == "wide").unwrap();
        let [width, height] = attachments(quote)[0].1;
        assert_eq!(width, f32::from(quote.inset.room));
        assert_eq!(height, (width * 0.4).round());
        assert!(quote.inset.quote > 0);
        let cells = rows.iter().find_map(|row| match &row.art {
            Art::Table { cells, header: false } => Some(cells),
            _ => None,
        }).unwrap();
        assert_eq!(attachments(&cells[0].rows[0]), [(0..10, [8., 20.])]);
        assert_eq!(linked_text(&cells[1].rows), [("next", "https://example.org")]);
        assert!(linked_text(&rows).contains(&("missing", "missing.png")));
    }

    #[test]
    fn an_escaped_bracket_opens_neither_a_link_nor_an_image() {
        let rows = Document::new(r"\[](https://example.org) \[é](a.png) ![\[](b.png) [a \[b](c.png)").wrap(1200);
        assert_eq!(linked_text(&rows), [(r"\[", "b.png"), (r"a \[b", "c.png")]);
    }

    #[test]
    fn inline_and_fenced_code_links_keep_filename_quotes_but_exclude_wrappers() {
        for &(code, expected) in content_links::CODE_LINK_CASES {
            let tick = if code.contains('`') { "``" } else { "`" };
            let rows = Document::new(&format!("{tick}{code}{tick}\n\n```text\n{code}\n```")).wrap(1200);
            let fence = rows.iter().position(|row| row.kind == NoteKind::Code).unwrap();
            for rendered in [&rows[..fence], &rows[fence..]] {
                let links: Vec<_> = linked_text(rendered).into_iter().map(|(label, url)| {
                    assert_eq!(label, url, "{code}");
                    let (path, line) = content_links::file_line(url).unwrap();
                    (label, path, line)
                }).collect();
                assert_eq!(links, expected, "{code}");
            }
        }
    }

    #[test]
    fn table_columns_wrap_independently_and_keep_link_targets() {
        let doc = Document::new(concat!(
            "| **Name** | Result | File |\n",
            "| :--- | :---: | ---: |\n",
            "| red \\| green | `a+b` | [reader name](src/main.rs:17) |\n\n",
            "After."
        ));
        for (width, lines) in [(174, 2), (480, 1)] {
            let rows = doc.wrap(width);
            let Art::Table { cells: head, header: true } = &rows[0].art else { panic!("{rows:?}") };
            let Art::Table { cells, header: false } = &rows[1].art else { panic!("{rows:?}") };
            assert_eq!(head[0].rows[0].text.as_ref(), "Name");
            assert!(cells.iter().map(|cell| cell.width).sum::<u16>() <= width);
            assert_eq!(cells.iter().map(|cell| cell.rows[0].inset.align).collect::<Vec<_>>(),
                [Align::Left, Align::Center, Align::Right]);
            assert_eq!(cells[0].rows.iter().map(|row| row.text.as_ref()).collect::<Vec<_>>().join(" "), "red | green");
            assert_eq!(cells[1].rows[0].text.as_ref(), "a+b");
            assert_eq!(linked_text(&cells[2].rows).iter().map(|&(label, url)| {
                assert_eq!(url, "src/main.rs:17");
                label
            }).collect::<Vec<_>>().join(" "), "reader name");
            assert_eq!(cells.iter().map(|cell| cell.rows.len()).max(), Some(lines));
            assert_eq!(rows.last().unwrap().text.as_ref(), "After.");
        }
    }

    #[test]
    fn task_state_is_only_read_from_list_markers_and_hangs_after_wrapping() {
        let rows = Document::new("- [x] Applied patch\n- [ ] Test\n- [x]literal\n\n[ ] outside").wrap(80);
        assert_eq!(rows[0].marker.text(), "☑");
        assert_eq!(rows[0].text.as_ref(), "Applied");
        assert_eq!(rows[1].text.as_ref(), "patch");
        assert_eq!(rows[1].inset.list, rows[0].inset.list);
        assert!(rows[1].marker.text().is_empty());
        assert_eq!(rows[2].marker.text(), "☐");
        assert_eq!(rows[3].marker.text(), "•");
        assert_eq!(rows.last().unwrap().text.as_ref(), "[ ] outside");
    }

    fn linked_text(rows: &[Row]) -> Vec<(&str, &str)> {
        rows.iter().flat_map(|row| {
            row.links.iter().map(|link| (&row.text[link.label.clone()], link.url.as_ref()))
        }).collect()
    }

    #[test]
    fn empty_fences_and_blank_notes_have_no_body() {
        for markdown in ["", " \t\n\t", "\n```\n\n```\n", "> ~~~\n> ~~~\n", "#\n>\n"] {
            assert!(Document::new(markdown).wrap(100).is_empty(), "{markdown:?}");
        }
    }

    #[test]
    fn narrow_rows_keep_combining_and_emoji_clusters_intact() {
        let rows = Document::new("e\u{301}👩‍🔬漢b").wrap(12);
        assert_eq!(
            rows.iter().map(|row| row.text.as_ref()).collect::<Vec<_>>(),
            ["e\u{301}", "👩‍🔬", "漢", "b"],
        );
        let rows = Document::new("a \u{301}b").wrap(10);
        assert_eq!(
            rows.iter().map(|row| row.text.as_ref()).collect::<Vec<_>>(),
            ["a", " \u{301}", "b"],
        );
    }

    #[test]
    fn an_oversized_grapheme_is_not_sent_to_the_painter() {
        let markdown = format!("Readable\nx{}", "\u{301}".repeat(1024));
        let rows = Document::new(&markdown).wrap(200);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].text.as_ref(), "Readable");
        assert!(rows[1].is_footer());
    }

    #[test]
    fn huge_notes_and_transport_truncation_have_one_final_footer() {
        let cluster = "👩‍🔬";
        let markdown = cluster.repeat(500_000);
        for width in [16, 500] {
            let rows = Document::new(&markdown).wrap(width);
            assert!(rows.len() <= MAX_ROWS);
            assert_eq!(rows.iter().filter(|row| row.is_footer()).count(), 1);
            assert!(rows.last().unwrap().is_footer());
            assert!(rows[..rows.len() - 1].iter().all(|row| {
                !row.text.is_empty() && row.text.as_ref().graphemes(true).all(|piece| piece == cluster)
            }));
        }
        let rows = Document::new(&"item\n".repeat(2000)).wrap(100);
        assert_eq!(rows.len(), MAX_ROWS);
        assert_eq!(rows.iter().filter(|row| row.is_footer()).count(), 1);
        assert!(rows.last().unwrap().is_footer());

        let mut document = Document::new("Short fallback");
        document.mark_truncated();
        let rows = document.wrap(200);
        assert_eq!(rows[0].text.as_ref(), "Short fallback");
        assert!(rows[1].is_footer());
    }

    #[test]
    fn the_footer_of_a_note_that_starts_with_empty_headings_is_no_line_of_it() {
        let markdown = "#\n".repeat(40_000);
        let document = Document::new(&markdown);
        let rows = document.wrap(200);
        assert!(rows.len() == 1 && rows[0].is_footer());
        assert_eq!(document.line_at(&NoteLines::new(&markdown, heads_table), &rows, rows[0].slots.start as f64 + 1.), None);
    }
}
