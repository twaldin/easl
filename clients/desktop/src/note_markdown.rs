use super::{Keys, PREVIEW_LINE, Tool, Viewer, ZoomText, pixels};
use super::miniature::Pen;
use super::note_math::{self, Formula};
use super::note_mermaid::{self, Diagram, Failure};
use super::{content_links, file_open};
use crate::settings;
use crate::palette::{tint, ACCENT, HAIRLINE, HIGHLIGHT, INK, MUTED, OUTLINE, PANEL, rgb};
use easl_desktop::{BodyFont, Frame, MermaidLine, NoteKind, note_lines};
use gpui::{
    ClickEvent, Context, Div, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, Pixels,
    Point, Role, SharedString, Window, div, prelude::*, px, };
use std::{borrow::Cow, iter::Peekable, ops::Range, sync::Arc};
use unicode_segmentation::UnicodeSegmentation;

#[path = "note_rich.rs"]
mod rich;
use rich::{Align, StyleRun};
pub(super) use rich::{BOLD, CODE, ITALIC, LINK, MARK, STRIKE, written};

const MAX_BYTES: usize = 64 * 1024;
const MAX_ROWS: usize = 1536;
const MAX_ROW_BYTES: usize = 1024;
const MAX_FENCES: usize = 20;

pub(super) type DiagramResult = Result<Arc<Diagram>, Failure>;

#[derive(Clone, Debug)]
pub(super) enum DiagramState {
    Source,
    /// Drawn for another width, and shown until it is drawn for this one.
    Old(DiagramResult),
    Shown(DiagramResult),
}

#[derive(Clone, Debug)]
struct MathRun {
    at: Range<usize>,
    display: bool,
    formula: Option<Arc<Formula>>,
}

#[derive(Clone, Debug)]
struct Fence {
    source: Arc<str>,
    request: Result<usize, &'static str>,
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
    math: Vec<MathRun>,
    fence: Option<Fence>,
    table: Option<Box<TableRow>>,
    continues: bool,
}

#[derive(Clone, Debug)]
struct InlineLink {
    label: Range<usize>,
    url: Option<SharedString>,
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
        let mut open: Option<(Block, String)> = None;
        let (mut occurrences, mut requests) = (0, 0);
        let mut at = 0;
        let mut lines = note_lines(markdown).peekable();
        'read: while let Some(mut line) = lines.next() {
            if !matches!(line.mermaid, Some(MermaidLine::Source))
                && let Some((mut block, source)) = open.take()
            {
                let request = if !matches!(line.mermaid, Some(MermaidLine::Close)) {
                    Err("Unclosed Mermaid fence")
                } else if occurrences > MAX_FENCES || source.len() > note_mermaid::MAX_SOURCE_BYTES {
                    Err("Mermaid diagram exceeds limits")
                } else {
                    requests += 1;
                    Ok(requests - 1)
                };
                block.fence = Some(Fence { source: Arc::from(source), request });
                blocks.push(block);
            }
            if blocks.len() + table_cells >= row_limit {
                truncated = true;
                break;
            }
            let mut marker = Marker::new(line.marker);
            let quotes = line.quotes.min(3) as u8;
            let list_columns = line.list_columns.min(12) as u8;
            match line.mermaid {
                Some(MermaidLine::Open) => {
                    occurrences += 1;
                    shows = true;
                    if may_link {
                        source.push(SourceLine { text: "", spaces: 0, limit: 0 });
                    }
                    open = Some((Block {
                        at, text: "".into(), kind: NoteKind::Code, quotes, list_columns, marker,
                        links: Vec::new(), styles: Vec::new(), math: Vec::new(), fence: None, table: None,
                        continues: false,
                    }, String::new()));
                    continue;
                }
                Some(MermaidLine::Close) => continue,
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
            if let Some((block, source)) = &mut open {
                if source.is_empty() {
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
        if let Some((mut block, source)) = open {
            block.fence = Some(Fence { source: Arc::from(source), request: Err("Unclosed Mermaid fence") });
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
        if blocks.iter().any(|block| block.kind != NoteKind::Code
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

    pub(super) fn diagrams(&self, width: u16) -> impl Iterator<Item = (&Arc<str>, u16)> {
        self.blocks.iter().filter_map(move |block| {
            let fence = block.fence.as_ref()?;
            fence.request.ok()?;
            let inset = Inset::new(block, width);
            Some((&fence.source, inset.room + 2 * inset.code))
        })
    }

    pub(super) fn wrap(&self, width: u16) -> Vec<Row> {
        self.wrap_diagrams(width, &[])
    }

    pub(super) fn wrap_diagrams(&self, width: u16, diagrams: &[DiagramState]) -> Vec<Row> {
        let mut rows = Rows { items: Vec::new(), budget: self.row_limit };
        let complete = self.blocks.iter().all(|block| wrap_block(&mut rows, block, width, diagrams));
        let truncated = self.truncated || !complete;
        if truncated {
            rows.items.truncate(self.row_limit - 1);
            rows.budget = 1;
            rows.push(NoteKind::Prose, Inset::default(), Marker::default(),
                "Note cut at preview limit".into(), Art::Footer);
        }
        rows.items
    }
}

/// What of a note's Markdown a click is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hit {
    Text(usize),
    /// The box of the task whose text starts here.
    Task(usize),
}

impl Document {
    /// What of `markdown`, which this is the document of, is `x` from the left in `row` of its text.
    pub(super) fn hit(
        &self, markdown: &str, width: u16, diagrams: &[DiagramState], [x, row]: [f32; 2], window: &Window,
    ) -> Hit {
        let mut wrapped = Rows { items: Vec::new(), budget: self.row_limit };
        for (index, block) in self.blocks.iter().enumerate() {
            let first = wrapped.items.len();
            if !wrap_block(&mut wrapped, block, width, diagrams) {
                break;
            }
            let rows = &wrapped.items[first..];
            let Some(at) = rows.iter().position(|shown| shown.slots.end as f32 > row) else { continue };
            let left = f32::from(rows[at].inset.quote + rows[at].inset.list);
            if at == 0 && block.marker.task.is_some() && (left - 17. ..left + 2.).contains(&x) {
                return Hit::Task(block.at);
            }
            let end = self.blocks[index..].iter().map(|next| next.at).find(|&next| next > block.at).unwrap_or(markdown.len());
            let source = &markdown[block.at..end];
            let place = if let Art::Table { cells, .. } = &rows[at].art {
                let mut left = left;
                let mut column = 0;
                while column + 1 < cells.len() && x >= left + f32::from(cells[column].width) {
                    left += f32::from(cells[column].width);
                    column += 1;
                }
                let cell = &cells[column];
                let line = source.lines().next().unwrap_or_default();
                let Some(source) = rich::cells(line).and_then(|parts| parts.get(column).copied()) else {
                    return Hit::Text(block.at + line.len());
                };
                let row = row - rows[at].slots.start as f32;
                let at = cell.rows.iter().position(|shown| shown.slots.end as f32 > row).unwrap_or(cell.rows.len().max(1) - 1);
                offset_in(markdown, source).unwrap_or(block.at)
                    + place_in(source, &cell.rows, at, x - left - f32::from(cell.padding), window)
            } else {
                block.at + place_in(source, rows, at, x, window)
            };
            return Hit::Text(place);
        }
        Hit::Text(markdown.trim_end_matches('\n').len())
    }

    /// The first row of what the byte `at` of the Markdown is in.
    pub(super) fn row_of(&self, at: usize, width: u16, diagrams: &[DiagramState]) -> usize {
        let mut rows = Rows { items: Vec::new(), budget: self.row_limit };
        let mut row = 0;
        for block in self.blocks.iter().take_while(|block| block.at <= at) {
            row = row_count(&rows.items);
            if !wrap_block(&mut rows, block, width, diagrams) {
                break;
            }
        }
        row
    }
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

/// Adds the rows of `block`. Returns whether all of them had room.
fn wrap_block(rows: &mut Rows, block: &Block, width: u16, diagrams: &[DiagramState]) -> bool {
    let inset = Inset::new(block, width);
    let mut marker = block.marker;
    if let Some(fence) = &block.fence {
        let status = match fence.request.map(|index| diagrams.get(index)) {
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
        let source = fence.source.strip_suffix('\n').unwrap_or(&fence.source);
        return wrap_text(rows, block.kind, inset, &mut marker, source, (&[], &[], &[]));
    }
    if let Some(table) = &block.table {
        wrap_table(rows, inset, table)
    } else if let [run] = block.math.as_slice()
        && run.display
        && block.kind == NoteKind::Prose
        && block.links.is_empty()
        && block.text.trim().len() == run.at.len()
        && let Some(formula) = &run.formula
    {
        rows.push(block.kind, inset, marker, "".into(), Art::Display(formula.clone()))
    } else {
        wrap_text(rows, block.kind, inset, &mut marker, &block.text, (&block.math, &block.links, &block.styles))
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
        if raw.text.contains('[') && raw.text.contains(':') {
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
                // An image shows as a link to its tile, unless it is itself the label of a link.
                let raw = image && !(brackets.is_empty() && file_open::media_link(url));
                if raw || label.trim().is_empty() || !link_destination(url) {
                    let start = shown.len() + dest - copied;
                    links.push(InlineLink { label: start..start + len, url: None });
                    continue;
                }
                // Markdown links cannot contain another link.
                brackets.clear();
                shown.push_str(&text[copied..open]);
                let start = shown.len();
                links.retain(|link| link.label.end <= start);
                shown.push_str(label);
                links.push(InlineLink { label: start..shown.len(), url: Some(url.into()) });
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
            while blocks.peek().is_some_and(&same_paragraph) {
                text.push('\n');
                let mut next = blocks.next().unwrap();
                let start = text.len();
                for link in &mut next.links {
                    link.label = link.label.start + start..link.label.end + start;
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
            || (link.url.is_some() && link.label.start <= span.range.start && span.range.end <= link.label.end))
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
            block.math.push(MathRun {
                at: start..text.len(),
                display: span.display,
                formula: Formula::parse(span.latex, span.display).map(Arc::new),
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
    text: &str, (runs, links, styles): (&[MathRun], &[InlineLink], &[StyleRun]),
) -> bool {
    let prose = kind != NoteKind::Code;
    let mut links = links.iter().peekable();
    let mut runs_at_breaks = runs.iter().peekable();
    // A physical newline inside a typeset formula is not a row break.
    let breaks = text.match_indices('\n').map(|(at, _)| at).filter(|&at| {
        while runs_at_breaks.peek().is_some_and(|run| run.at.end <= at) {
            runs_at_breaks.next();
        }
        !runs_at_breaks.peek().is_some_and(|run| run.at.start < at && run.formula.is_some())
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
                    && let Some(formula) = &run.formula
                {
                    Unit {
                        source_bytes: run.at.len(),
                        painted_bytes: 0,
                        width: (formula.width() as usize).min(usize::from(inset.room.max(1))),
                        space: false,
                    }
                } else {
                    while styles.get(next_style).is_some_and(|style| style.at.end <= position) {
                        next_style += 1;
                    }
                    let rich = styles.get(next_style).filter(|style| style.at.start <= position).map_or(0, |run| run.style);
                    let style = if run.is_some() || rich & rich::CODE != 0 { NoteKind::Code } else { kind };
                    let (len, width, space) = if ascii {
                        let byte = tail.as_bytes()[0];
                        (1, ascii_advance(byte, style), byte.is_ascii_whitespace())
                    } else {
                        let boundary = next_run.map_or(tail.len(), |run| {
                            let end = if position < run.at.start { run.at.start } else { run.at.end };
                            (end - position).min(tail.len())
                        });
                        let cluster = tail[..boundary].graphemes(true).next().unwrap();
                        let first = cluster.as_bytes()[0];
                        let width = if first.is_ascii() && !cluster.contains('\u{fe0f}') {
                            ascii_advance(first, style)
                        } else {
                            16
                        };
                        (cluster.len(), width, cluster.chars().all(break_space))
                    };
                    Unit {
                        source_bytes: len, painted_bytes: len,
                        width: width + usize::from(rich & rich::BOLD != 0),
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
                        (start - start_at..end - start_at, run.formula.clone())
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

fn wrap_table(rows: &mut Rows, inset: Inset, table: &TableRow) -> bool {
    let columns = table.aligns.len() as u16;
    let mut cells = Vec::with_capacity(columns as usize);
    for (column, &align) in table.aligns.iter().enumerate() {
        let width = inset.room / columns + u16::from(column < usize::from(inset.room % columns));
        let padding = 4.min(width / 4);
        let inset = Inset { room: width - padding * 2, align, ..Inset::default() };
        let mut wrapped = Rows { items: Vec::new(), budget: rows.budget };
        if let Some(cell) = table.cells.get(column)
            && !wrap_text(&mut wrapped, cell.kind, inset, &mut Marker::default(), &cell.text, (&cell.math, &cell.links, &cell.styles))
        {
            return false;
        }
        rows.budget = wrapped.budget;
        cells.push(WrappedCell { rows: wrapped.items.into_boxed_slice(), width, padding });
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
    width: usize,
    space: bool,
}

fn row_end(
    units: impl Iterator<Item = Unit>,
    room: u16,
    prose: bool,
) -> (usize, bool) {
    let mut end = 0;
    let mut used_width = 0;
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
        if end > 0 && (used_width + unit.width > usize::from(room)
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

// Use conservative advances for the platform fonts. Wrapping stays independent of GPUI shaping,
// which only runs for the visible rows.
fn ascii_advance(byte: u8, kind: NoteKind) -> usize {
    if kind == NoteKind::Code {
        return 7;
    }
    let pixels = match byte {
        b' ' | b'i' | b'l' | b'I' | b'!' | b'.' | b',' | b':' | b';' | b'\'' | b'|' => 5,
        b'm' | b'w' | b'M' | b'W' | b'@' | b'%' => 12,
        b'A'..=b'Z' | b'&' | b'#' | b'=' | b'+' | b'<' | b'>' | b'^' | b'~' => 10,
        _ => 8,
    };
    pixels + match kind {
        NoteKind::Heading(1) => 3,
        NoteKind::Heading(2) => 2,
        NoteKind::Heading(_) => 1,
        _ => 0,
    }
}

#[derive(Clone, Copy, Default, Debug)]
struct Inset {
    quote: u16,
    list: u16,
    code: u16,
    room: u16,
    align: Align,
}

impl Inset {
    fn new(block: &Block, width: u16) -> Self {
        let quote = (9 * u16::from(block.quotes)).min(width / 5);
        let extra = if block.marker.task.is_some() && block.marker.len > 1 { 14 } else { 0 };
        let list = (7 * u16::from(block.list_columns) + extra).min((width - quote) / 2);
        let code = if block.kind == NoteKind::Code { 5.min(width / 16) } else { 0 };
        Self { quote, list, code, room: width - quote - list - 2 * code, align: Align::Left }
    }
}

type InlinePart = (Range<usize>, Option<Arc<Formula>>);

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
        if start < link.label.end && let Some(url) = &link.url {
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
    width: u16,
    padding: u16,
}

#[derive(Debug)]
enum Art {
    Text,
    Inline(Box<[InlinePart]>),
    Display(Arc<Formula>),
    Diagram(Arc<Diagram>),
    Table { cells: Box<[WrappedCell]>, header: bool },
    Diagnostic,
    Footer,
}

struct Rows {
    items: Vec<Row>,
    budget: usize,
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
        let height = match &art {
            Art::Inline(parts) => parts.iter().filter_map(|(_, formula)| formula.as_ref())
                .map(|formula| formula.height() * formula.scale_to(inset.room))
                .fold(PREVIEW_LINE as f32, f32::max),
            Art::Display(formula) => formula.height() * formula.scale_to(inset.room.saturating_sub(12)) + 12.,
            Art::Diagram(diagram) => diagram.height() + 4.,
            Art::Table { cells, .. } => cells.iter().map(|cell| row_count(&cell.rows)).max().unwrap_or(1) as f32
                * PREVIEW_LINE as f32,
            _ => PREVIEW_LINE as f32,
        };
        let first = row_count(&self.items);
        let slots = (height / PREVIEW_LINE as f32).ceil().max(1.) as usize;
        self.items.push(Row { text, links, styles, kind, inset, marker, slots: first..first + slots, art });
        true
    }
}

pub(super) fn row_count(rows: &[Row]) -> usize {
    rows.last().map_or(0, |row| row.slots.end)
}

/// How much of the note is above the row `at`, in letters: the same however its text wraps.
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

/// The row that has `place` above it.
pub(super) fn row_at(rows: &[Row], mut place: f64) -> f64 {
    for row in rows {
        if place < row.letters() {
            return row.slots.start as f64 + place / row.letters() * row.slots.len() as f64;
        }
        place -= row.letters();
    }
    row_count(rows) as f64
}

#[derive(Debug)]
pub(super) struct Row {
    text: SharedString,
    links: Box<[RowLink]>,
    styles: Box<[StyleRun]>,
    kind: NoteKind,
    inset: Inset,
    marker: Marker,
    slots: Range<usize>,
    art: Art,
}

impl Row {
    pub(super) fn is_footer(&self) -> bool {
        matches!(self.art, Art::Footer)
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
        let (size, weight) = match self.kind {
            NoteKind::Heading(1) => (14., FontWeight::BOLD),
            NoteKind::Heading(2) => (13., FontWeight::SEMIBOLD),
            NoteKind::Heading(_) => (12., FontWeight::SEMIBOLD),
            NoteKind::Code => (11., FontWeight::NORMAL),
            _ => (12., FontWeight::NORMAL),
        };
        let parts: &[InlinePart] = if let Art::Inline(parts) = &self.art { parts } else { &[] };
        // Each stretch in one font, or one formula, with where it ends from the left.
        let mut stretches = Vec::new();
        let (mut at, mut left) = (0, 0.);
        while at < self.text.len() {
            let part = parts.iter().find(|(range, _)| range.end > at);
            let style = self.styles.iter().find(|run| run.at.end > at);
            let next = |range: Option<&Range<usize>>| range.map_or(self.text.len(), |range| if range.start > at { range.start } else { range.end });
            let end = next(part.map(|(range, _)| range)).min(next(style.map(|run| &run.at))).min(self.text.len());
            let part = part.filter(|(range, _)| range.start <= at);
            let layout = if let Some((range, Some(formula))) = part {
                left += formula.width() * formula.scale_to(self.inset.room);
                stretches.push((at, range.end, left, None));
                at = range.end;
                continue;
            } else {
                let marks = style.filter(|run| run.at.start <= at).map_or(0, |run| run.style);
                let mono = self.kind == NoteKind::Code || marks & CODE != 0 || part.is_some();
                let mut font = gpui::font(if mono { settings::mono() } else { settings::ui_font() });
                font.weight = if marks & BOLD != 0 { FontWeight::BOLD } else { weight };
                if marks & ITALIC != 0 {
                    font.style = gpui::FontStyle::Italic;
                }
                let run = gpui::TextRun {
                    len: end - at, font, color: rgb(INK).into(), background_color: None, underline: None, strikethrough: None,
                };
                window.text_system().layout_line(&self.text[at..end], gpui::px(if mono { 11. } else { size }), &[run], None)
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

    /// What stands before its text, and how wide that is.
    fn mark(&self) -> (SharedString, u16) {
        let width = 7 * (u16::from(self.marker.len) + 1);
        let (mark, width) = match self.marker.task.filter(|_| self.marker.len > 1) {
            Some(checked) => (format!("{} {}", self.marker.text(), if checked { "☑" } else { "☐" }).into(), width + 14),
            None => (self.marker.text().into(), width),
        };
        (mark, width.min(self.inset.list))
    }

    fn paint(
        &self, first: usize, last: usize, first_row: bool, padding: f32, zoom: f32, scope: Option<(&str, &Context<Viewer>)>,
    ) -> Div {
        let px = |length: f32| px(length * zoom);
        let left = self.inset.quote + self.inset.list;
        let mut row = div().absolute().left(px(padding)).right(px(padding))
            .top(px((self.slots.start as f32 - first as f32) * PREVIEW_LINE as f32))
            .h(px(self.slots.len() as f32 * PREVIEW_LINE as f32));
        if self.inset.quote > 0 {
            row = row.child(div().absolute().left_0().h_full().w(px(2.)).bg(rgb(OUTLINE)));
        }
        if self.marker.len > 0 {
            let (marker, width) = self.mark();
            row = row.child(
                div().absolute()
                    .left(px(f32::from(left - width)))
                    .w(px(f32::from(width)))
                    .pr(px(3.))
                    .font_family(settings::mono())
                    .text_size(px(11.))
                    .text_right()
                    .truncate()
                    .child(ZoomText::new(marker, zoom)),
            );
        }
        let content = div().ml(px(f32::from(left))).h_full();
        match &self.art {
            Art::Display(formula) => {
                let scale = formula.scale_to(self.inset.room.saturating_sub(12));
                return row.child(content.flex().items_center().justify_center().py(px(2.)).child(
                    div().flex().items_center().justify_center().w_full().h_full()
                        .border_1().border_color(rgb(HAIRLINE)).rounded(px(4.))
                        .bg(rgb(PANEL)).child(formula.paint(scale * zoom)),
                ));
            }
            Art::Diagram(diagram) => {
                return row.child(content.flex().items_center().justify_center().child(diagram.paint(zoom)));
            }
            Art::Diagnostic => {
                return row.child(content.flex().items_center().child(
                    div().rounded(px(4.)).px(px(5.)).bg(rgb(PANEL))
                        .text_size(px(10.)).truncate().child(ZoomText::new(self.text.clone(), zoom)),
                ));
            }
            Art::Table { cells, header } => {
                let local_first = first.saturating_sub(self.slots.start);
                let local_last = last.saturating_sub(self.slots.start);
                let mut table = content.id((SharedString::from(scope.map_or("", |(source, _)| source)), self.slots.start))
                    .flex().border_b_1().border_color(rgb(HAIRLINE));
                if *header {
                    table = table.bg(rgb(PANEL)).text_color(rgb(INK)).font_weight(FontWeight::BOLD);
                }
                return row.child(table.children(cells.iter().enumerate().map(|(column, cell)| {
                    let start = cell.rows.partition_point(|row| row.slots.end <= local_first);
                    div().id(("note-column", column)).relative().flex_none().h_full().w(px(f32::from(cell.width)))
                        .overflow_hidden().border_l_1().border_color(rgb(HAIRLINE))
                        .children(cell.rows[start..].iter().take_while(|row| row.slots.start < local_last)
                            .enumerate().map(|(index, row)| row.paint(
                                0, local_last, index == 0 && first_row, f32::from(cell.padding), zoom, scope,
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
        let font = if self.kind == NoteKind::Code {
            BodyFont::Mono
        } else {
            BodyFont::Prose
        };
        if font == BodyFont::Mono {
            content = content
                .bg(rgb(PANEL))
                .px(px(f32::from(self.inset.code)))
                .font_family(settings::mono())
                .text_size(px(11.))
                .text_color(rgb(INK));
        } else if let NoteKind::Heading(level) = self.kind {
            let (size, weight) = match level {
                1 => (14., FontWeight::BOLD),
                2 => (13., FontWeight::SEMIBOLD),
                _ => (12., FontWeight::SEMIBOLD),
            };
            content = content.text_size(px(size)).font_weight(weight).text_color(rgb(INK));
        } else if self.is_footer() {
            content = content.truncate();
        } else if self.inset.quote > 0 {
            content = content.text_color(tint(MUTED, 0xe0));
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
        if let Some((source, cx)) = scope.filter(|_| !self.links.is_empty()) {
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
                content = content.child(paint_link(link, label, body, source.clone(), first_row || !link.continuation, cx));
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
    fn draw_small(&self, at: [f64; 2], header: bool, scale: f64, pen: &mut Pen<'_>) {
        pen.within(at, |pen| self.draw_in(at, header, scale, pen));
    }

    fn draw_in(&self, [x, y]: [f64; 2], header: bool, scale: f64, pen: &mut Pen<'_>) {
        let px = |length: u16| f64::from(length) * scale;
        let line = PREVIEW_LINE * scale;
        let height = self.slots.len() as f64 * line;
        let left = self.inset.quote + self.inset.list;
        if self.inset.quote > 0 {
            pen.fill(Frame { x, y, w: 2. * scale, h: height }, OUTLINE);
        }
        let small = pen.style(true, FontWeight::NORMAL, [11. * scale, line], MUTED);
        if self.marker.len > 0 {
            let (text, width) = self.mark();
            let run = (text.len(), small.font, small.color);
            pen.runs(text, vec![run], small, [x + px(left - width), y], px(width) - 3. * scale, 1, 1.);
        }
        let x = x + px(left);
        let room = px(self.inset.room + 2 * self.inset.code);
        let area = Frame { x, y, w: room, h: height };
        let point = pen.point();
        match &self.art {
            Art::Display(_) | Art::Diagnostic => {
                pen.rounded(area, 4. * scale, PANEL, Some(HAIRLINE));
                let run = (self.text.len(), small.font, small.color);
                pen.runs(self.text.clone(), vec![run], small, [x, y + (height - line) / 2.], room, 1, 0.5);
                return;
            }
            // It is in the middle of all the room there is, and other rows only take what their text needs.
            Art::Diagram(diagram) => {
                let w = pen.right() - pen.whole(8.) - x;
                return diagram.draw_small(Frame { w, ..area }, scale, pen);
            }
            Art::Table { cells, header } => {
                let width = cells.iter().map(|cell| px(cell.width)).sum();
                if *header {
                    pen.fill(Frame { w: width, ..area }, PANEL);
                }
                let mut left = x;
                for cell in cells {
                    pen.within([left, y], |pen| {
                        pen.fill(Frame { x: left, w: point, ..area }, HAIRLINE);
                        for row in &cell.rows {
                            row.draw_small([left + point + px(cell.padding), y + row.slots.start as f64 * line], *header, scale, pen);
                        }
                    });
                    left += px(cell.width);
                }
                return pen.fill(Frame { y: y + height - point, w: width, h: point, ..area }, HAIRLINE);
            }
            _ => {}
        }
        if self.kind == NoteKind::Rule {
            return pen.fill(Frame { y: y + (height - point) / 2., h: point, ..area }, HAIRLINE);
        }
        let (code, size, weight, color) = match self.kind {
            NoteKind::Code => (true, 11., FontWeight::NORMAL, INK),
            NoteKind::Heading(1) => (false, 14., FontWeight::BOLD, INK),
            NoteKind::Heading(2) => (false, 13., FontWeight::SEMIBOLD, INK),
            NoteKind::Heading(_) => (false, 12., FontWeight::SEMIBOLD, INK),
            _ if header => (false, 12., FontWeight::BOLD, INK),
            _ => (false, 12., FontWeight::NORMAL, MUTED),
        };
        if code {
            pen.fill(area, PANEL);
        }
        let style = pen.style(code, weight, [size * scale, line], color);
        let mut runs = Vec::new();
        let mut at = 0;
        while at < self.text.len() {
            let marked = self.styles.iter().find(|style| style.at.end > at);
            let link = self.links.iter().find(|link| link.label.end > at);
            // Up to where the style or the link ends, or the next one begins.
            let end = [marked.map(|style| &style.at), link.map(|link| &link.label)].into_iter().flatten()
                .map(|range| if range.start > at { range.start } else { range.end })
                .min().unwrap_or(self.text.len());
            let marks = marked.filter(|style| style.at.start <= at).map_or(0, |style| style.style);
            let font = if marks == 0 { style.font } else {
                let weight = if marks & rich::BOLD != 0 { FontWeight::BOLD } else { weight };
                pen.font(code || marks & rich::CODE != 0, weight, marks & rich::ITALIC != 0)
            };
            let linked = link.is_some_and(|link| link.label.start <= at);
            runs.push((end - at, font, if linked { ACCENT } else { color }));
            at = end;
        }
        let lead = match self.inset.align { Align::Left => 0., Align::Center => 0.5, Align::Right => 1. };
        pen.within([x, y], |pen| pen.runs(self.text.clone(), runs, style, [x + px(self.inset.code), y], px(self.inset.room), 1, lead));
    }

    fn paint_inline(&self, range: Range<usize>, parts: &mut &[InlinePart], zoom: f32) -> Div {
        let mut end = range.start;
        let mut content = div().flex_none().flex().items_center();
        while let Some(((part, formula), rest)) = parts.split_first().filter(|((part, _), _)| part.start < range.end) {
            if end < part.start {
                content = self.paint_styled(content, end..part.start, zoom);
            }
            content = content.child(if let Some(formula) = formula {
                formula.paint(formula.scale_to(self.inset.room) * zoom)
            } else {
                div().flex_none().font_family(settings::mono()).text_size(px(11. * zoom)).font_weight(FontWeight::NORMAL)
                    .child(ZoomText::new(&self.text[part.clone()], zoom))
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
                span = span.font_family(settings::mono()).text_size(px(11. * zoom)).bg(rgb(PANEL));
            }
            if run.style & rich::BOLD != 0 {
                span = span.font_weight(FontWeight::BOLD);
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

fn activate_link(viewer: &mut Viewer, source: &str, target: &str, window: &mut Window, cx: &mut Context<Viewer>) {
    if target.starts_with("easl:") {
        viewer.open_note_link(source, target, window, cx);
    } else {
        viewer.open_note_content_link(source, target, window, cx);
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
        .underline()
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
                    activate_link(viewer, &source, &url, window, cx);
                }
            }
        }))
        .on_key_down(cx.listener({
            let url = link.url.clone();
            move |viewer, event: &KeyDownEvent, window, cx| {
                cx.stop_propagation();
                let Some(held) = viewer.held(event) else { return };
                let key = &event.keystroke;
                if viewer.answering.held(key, held) || viewer.focus_note_tab(key, false, window, cx)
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
                        activate_link(viewer, &source, &url, window, cx);
                    }
                    _ => {}
                }
            }
        }))
}

/// Draws the `visible` rows from `first` on in the picture of a tile, from `x` and `y` on, with text
/// `scale` times as large as at 100%.
pub(super) fn draw_small(rows: &[Row], first: usize, visible: usize, at: [f64; 2], scale: f64, pen: &mut Pen<'_>) {
    let total = row_count(rows);
    let first = first.min(total.saturating_sub(visible));
    let start = rows.partition_point(|row| row.slots.end <= first);
    pen.within(at, |pen| {
        for row in rows[start..].iter().take_while(|row| row.slots.start < first + visible) {
            let down = (row.slots.start as f64 - first as f64) * PREVIEW_LINE * scale;
            row.draw_small([at[0] + 8., at[1] + down], false, scale, pen);
        }
        if total > visible {
            let height = visible as f64 * PREVIEW_LINE * scale;
            let thumb = height * visible as f64 / total as f64;
            let y = at[1] + (height - thumb) * first as f64 / (total - visible) as f64;
            pen.thumb(y, thumb);
        }
    });
}

/// The `visible` rows from `first` on, `height` px high in all, on a tile drawn at the zoom `tile`,
/// with text `zoom` times as large as at 100%.
pub(super) fn paint(
    rows: &[Row], first: usize, visible: usize, height: f64, [tile, zoom]: [f32; 2], bar: bool,
    scope: Option<(&str, &Context<Viewer>)>,
) -> Div {
    let total = row_count(rows);
    let first = first.min(total.saturating_sub(visible));
    let start = rows.partition_point(|row| row.slots.end <= first);
    let body = div()
        .relative()
        .h(pixels(height))
        .line_height(px(PREVIEW_LINE as f32 * zoom))
        .overflow_hidden()
        .text_size(px(12. * zoom))
        .text_color(rgb(MUTED))
        // The note's content zoom leaves the space beside the text as it is.
        .children(rows[start..].iter().take_while(|row| row.slots.start < first + visible)
            .enumerate().map(|(index, row)| row.paint(first, first + visible, index == 0, 8. * tile / zoom, zoom, scope)));
    if !bar || total <= visible || height < 6. {
        return body;
    }
    let px = |length: f32| px(length * tile);
    let thumb = (height * visible as f64 / total as f64).clamp(6., height);
    let top = (height - thumb) * first as f64 / (total - visible) as f64;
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
            && parts.iter().all(|(_, formula)| formula.is_some())
            && &rows[0].text[parts[1].0.clone()] == r"$a\$b$"));
        let display = rows.iter().find(|row| matches!(row.art, Art::Display(_))).unwrap();
        assert!(display.slots.len() > 1);
        assert!(rows.iter().any(|row| row.text == "$foo$ and $$bar$$ and \\$literal\\$"
            && row.kind == NoteKind::Code));
        let broken = rows.last().unwrap();
        assert_eq!(broken.text.as_ref(), r"Broken $\notarealcommand{x\$y}$ and escaped $x$ stay prose.");
        assert!(matches!(&broken.art, Art::Inline(parts) if parts.len() == 1
            && parts[0].1.is_none()
            && &broken.text[parts[0].0.clone()] == r"$\notarealcommand{x\$y}$"));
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
                if parts.len() == 1 && parts[0].1.is_some() && &row.text[parts[0].0.clone()] == "$$E=mc^2$$")));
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
        assert!(matches!(&row.art, Art::Inline(parts) if parts.len() == 1 && parts[0].1.is_some()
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
                if matches!(parts.as_ref(), [(range, Some(_))] if row.text[range.clone()] == span)));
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
                        let [(range, None)] = parts.as_ref() else { panic!("not literal math: {row:?}") };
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
            if matches!(parts.as_ref(), [(range, Some(_))] if first.text[range.clone()] == span)));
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
            if matches!(parts.as_ref(), [(range, Some(_))] if &row.text[range.clone()] == "$z$")));
    }

    #[test]
    fn over_limit_display_source_wraps_in_code_font_without_losing_spaces_or_escapes() {
        let raw = format!(r"$$x{}\$y$$", "  ".repeat(1024));
        let rows = Document::new(&raw).wrap(35);
        let mut source = String::new();
        for row in &rows {
            let Art::Inline(parts) = &row.art else { panic!("not code source: {row:?}") };
            let [(range, None)] = parts.as_ref() else { panic!("not code source: {row:?}") };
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
        let rendered = doc.wrap_diagrams(480, &[DiagramState::Shown(result)]);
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
                (NoteKind::Prose, "Quote", "", 9),
                (NoteKind::Prose, "quote continuation", "", 9),
                (NoteKind::Prose, "Nested", "", 18),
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
        let narrow = doc.wrap(85);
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
        let narrow = doc.wrap(43);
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
        for width in [174, 480] {
            let rows = doc.wrap(width);
            let Art::Table { cells: head, header: true } = &rows[0].art else { panic!("{rows:?}") };
            let Art::Table { cells, header: false } = &rows[1].art else { panic!("{rows:?}") };
            assert_eq!(head[0].rows[0].text.as_ref(), "Name");
            assert_eq!(cells.iter().map(|cell| cell.width).sum::<u16>(), width);
            assert_eq!(cells.iter().map(|cell| cell.rows[0].inset.align).collect::<Vec<_>>(),
                [Align::Left, Align::Center, Align::Right]);
            assert_eq!(cells[0].rows.iter().map(|row| row.text.as_ref()).collect::<Vec<_>>().join(" "), "red | green");
            assert_eq!(cells[1].rows[0].text.as_ref(), "a+b");
            assert_eq!(linked_text(&cells[2].rows).iter().map(|&(label, url)| {
                assert_eq!(url, "src/main.rs:17");
                label
            }).collect::<Vec<_>>().join(" "), "reader name");
            assert_eq!(rows[1].slots.len(), if width == 174 { 2 } else { 1 });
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
}
