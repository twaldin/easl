use super::{CanvasHit, Keys, MONO, PREVIEW_LINE, Tool, Viewer, pixels, xy};
use crate::palette::{ACCENT, HAIRLINE, HIGHLIGHT, INK, MUTED, OUTLINE, PANEL};
use easl_desktop::{BodyFont, NoteKind, note_lines};
use gpui::{
    ClickEvent, Context, Div, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, Pixels,
    Point, Role, SharedString, Window, div, prelude::*, px, rgb, rgba,
};
use std::{borrow::Cow, iter::Peekable, ops::Range};
use unicode_segmentation::UnicodeSegmentation;

const MAX_BYTES: usize = 64 * 1024;
const MAX_ROWS: usize = 1536;
const MAX_ROW_BYTES: usize = 1024;

#[derive(Debug)]
pub(super) struct Document {
    blocks: Box<[Block]>,
    truncated: bool,
}

#[derive(Debug)]
struct Block {
    text: Box<str>,
    links: Box<[InlineLink]>,
    kind: NoteKind,
    quotes: u8,
    list_columns: u8,
    marker: Marker,
}

#[derive(Debug)]
struct InlineLink {
    label: Range<usize>,
    url: SharedString,
}

#[derive(Clone, Copy)]
struct SourceLine<'a> {
    text: &'a str,
    spaces: usize,
    limit: usize,
    continues: bool,
}

// An ordered marker contains at most nine ASCII digits and a delimiter.
#[derive(Clone, Copy, Default, Debug)]
struct Marker {
    bytes: [u8; 10],
    len: u8,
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
        match self.len {
            0 => "",
            1 => "•",
            len => str::from_utf8(&self.bytes[..usize::from(len)]).unwrap(),
        }
    }
}

impl Document {
    pub(super) fn new(markdown: &str) -> Self {
        let mut truncated = markdown.len() > MAX_BYTES;
        let markdown = bounded_prefix(markdown, MAX_BYTES);
        let may_link = markdown.contains("easl:");
        let mut source = Vec::new();
        let mut blocks: Vec<Block> = Vec::new();
        let mut remaining = MAX_BYTES;
        let mut shows = false;
        for line in note_lines(markdown) {
            let marker = Marker::new(line.marker);
            let quotes = line.quotes.min(3) as u8;
            let list_columns = line.list_columns.min(12) as u8;
            match line.kind {
                NoteKind::Underline(level) => {
                    for block in blocks.iter_mut().rev() {
                        if block.kind != NoteKind::Prose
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
            if blocks.len() == MAX_ROWS {
                truncated = true;
                break;
            }
            if may_link {
                let continues = line.kind == NoteKind::Prose && marker.len == 0
                    && blocks.last().is_some_and(|last| {
                        last.kind == NoteKind::Prose
                            && (last.quotes, last.list_columns) == (quotes, list_columns)
                    });
                source.push(SourceLine { text: line.text, spaces: line.spaces, limit: remaining, continues });
            }
            let (text, cut) = normalized(line.text.into(), line.spaces, line.kind, remaining, &mut []);
            remaining -= text.len();
            shows |= !text.trim().is_empty() || marker.len != 0 || line.kind == NoteKind::Rule;
            blocks.push(Block { text, links: Box::default(), kind: line.kind, quotes, list_columns, marker });
            if cut {
                truncated = true;
                break;
            }
        }
        if !shows {
            blocks.clear();
        } else if blocks.last().is_some_and(|block| block.kind == NoteKind::Blank) {
            blocks.pop();
        }
        if may_link {
            recognize_links(&mut blocks, &source);
        }
        Self { blocks: blocks.into_boxed_slice(), truncated }
    }

    pub(super) fn mark_truncated(&mut self) {
        self.truncated = true;
    }

    /// `width` is in screen pixels inside the note's 8 px padding. The thumb lives in the padding.
    pub(super) fn wrap(&self, width: u16) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut truncated = self.truncated;
        'blocks: for block in &self.blocks {
            let inset = Inset::new(block, width);
            let mut text = block.text.as_ref();
            let ascii = text.is_ascii();
            let prose = block.kind != NoteKind::Code;
            let mut marker = block.marker;
            let mut links = block.links.iter().peekable();
            loop {
                if rows.len() == MAX_ROWS {
                    truncated = true;
                    break 'blocks;
                }
                let (end, cut) = if ascii {
                    let units = text.bytes().enumerate().map(|(at, byte)| {
                        (at, 1, ascii_advance(byte, block.kind), byte.is_ascii_whitespace())
                    });
                    row_end(units, inset.room, prose)
                } else {
                    let units = text.grapheme_indices(true).map(|(at, cluster)| {
                        let first = cluster.as_bytes()[0];
                        let width = if first.is_ascii() && !cluster.contains('\u{fe0f}') {
                            ascii_advance(first, block.kind)
                        } else {
                            16
                        };
                        (at, cluster.len(), width, cluster.chars().all(break_space))
                    });
                    row_end(units, inset.room, prose)
                };
                if end > 0 || !cut {
                    rows.push(Row {
                        text: text[..end].into(),
                        links: row_links(&mut links, block.text.len() - text.len(), end),
                        kind: block.kind,
                        inset,
                        marker,
                        footer: false,
                    });
                }
                if cut {
                    truncated = true;
                    break 'blocks;
                }
                if end == text.len() {
                    break;
                }
                text = &text[end..];
                if prose {
                    if ascii {
                        text = text.trim_start_matches(break_space);
                    } else {
                        let at = text.grapheme_indices(true)
                            .find(|(_, cluster)| !cluster.chars().all(break_space))
                            .map_or(text.len(), |(at, _)| at);
                        text = &text[at..];
                    }
                    if text.is_empty() {
                        break;
                    }
                }
                marker = Marker::default();
            }
        }
        if truncated {
            rows.truncate(MAX_ROWS - 1);
            rows.push(Row {
                text: "Note cut at preview limit".into(),
                links: Box::default(),
                kind: NoteKind::Prose,
                inset: Inset::default(),
                marker: Marker::default(),
                footer: true,
            });
        }
        rows
    }
}

fn recognize_links(mut blocks: &mut [Block], mut source: &[SourceLine<'_>]) {
    while !blocks.is_empty() {
        let count = 1 + source[1..blocks.len()].iter().take_while(|line| line.continues).count();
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
    while let Some(next) = text[at..].find(['[', ']', '\\', '`', '!']) {
        at += next + 1;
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
                let label = &text[open + 1..at - 1];
                at += len;
                if image || images > 0 {
                    continue;
                }
                // Markdown links cannot contain another link.
                brackets.clear();
                if label.trim().is_empty() || !url.starts_with("easl:") {
                    continue;
                }
                shown.push_str(&text[copied..open]);
                let start = shown.len();
                shown.push_str(label);
                links.push(InlineLink { label: start..shown.len(), url: url.into() });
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
        line.links = links.into_boxed_slice();
    }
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

fn row_end(
    units: impl Iterator<Item = (usize, usize, usize, bool)>,
    room: u16,
    prose: bool,
) -> (usize, bool) {
    let mut end = 0;
    let mut used = 0;
    let mut word_end = 0;
    let mut was_space = false;
    for (at, len, width, whitespace) in units {
        if len > MAX_ROW_BYTES {
            return (end, true);
        }
        let space = prose && whitespace;
        if space && !was_space && at != 0 {
            word_end = at;
        }
        if end > 0 && (used + width > usize::from(room) || at + len > MAX_ROW_BYTES) {
            return (if word_end > 0 { word_end } else { end }, false);
        }
        end = at + len;
        was_space = space;
        used += width;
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
}

impl Inset {
    fn new(block: &Block, width: u16) -> Self {
        let quote = (9 * u16::from(block.quotes)).min(width / 5);
        let list = (7 * u16::from(block.list_columns)).min((width - quote) / 2);
        let code = if block.kind == NoteKind::Code { 5.min(width / 16) } else { 0 };
        Self { quote, list, code, room: width - quote - list - 2 * code }
    }
}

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
        if start < link.label.end {
            visible.push(RowLink {
                label: link.label.start.saturating_sub(start)..(link.label.end.min(end) - start),
                url: link.url.clone(),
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
pub(super) struct Row {
    text: SharedString,
    links: Box<[RowLink]>,
    kind: NoteKind,
    inset: Inset,
    marker: Marker,
    footer: bool,
}

impl Row {
    pub(super) fn is_footer(&self) -> bool {
        self.footer
    }

    fn paint(&self, source: &str, index: usize, first: bool, cx: &Context<Viewer>) -> Div {
        let left = self.inset.quote + self.inset.list;
        let mut row = div().relative().h(pixels(PREVIEW_LINE));
        if self.inset.quote > 0 {
            row = row.child(div().absolute().left_0().h_full().w(px(2.)).bg(rgb(OUTLINE)));
        }
        if self.marker.len > 0 {
            let width = (7 * (u16::from(self.marker.len) + 1)).min(self.inset.list);
            row = row.child(
                div().absolute()
                    .left(px(f32::from(left - width)))
                    .w(px(f32::from(width)))
                    .pr(px(3.))
                    .font_family(MONO)
                    .text_size(px(11.))
                    .text_right()
                    .truncate()
                    .child(SharedString::from(self.marker.text())),
            );
        }
        let content = div().ml(px(f32::from(left))).h_full();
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
                .font_family(MONO)
                .text_size(px(11.))
                .text_color(rgb(INK));
        } else if let NoteKind::Heading(level) = self.kind {
            let (size, weight) = match level {
                1 => (14., FontWeight::BOLD),
                2 => (13., FontWeight::SEMIBOLD),
                _ => (12., FontWeight::SEMIBOLD),
            };
            content = content.text_size(px(size)).font_weight(weight).text_color(rgb(INK));
        } else if self.footer {
            content = content.truncate();
        } else if self.inset.quote > 0 {
            content = content.text_color(rgba((MUTED << 8) | 0xe0));
        }
        if self.links.is_empty() {
            return row.child(content.child(self.text.clone()));
        }
        let source = SharedString::from(source);
        let mut content = content.id((source.clone(), index)).flex();
        let mut end = 0;
        for link in &self.links {
            if end < link.label.start {
                content = content.child(div().flex_none().child(SharedString::from(&self.text[end..link.label.start])));
            }
            end = link.label.end;
            content = content.child(paint_link(
                link,
                SharedString::from(&self.text[link.label.clone()]),
                source.clone(),
                first || !link.continuation,
                cx,
            ));
        }
        if end < self.text.len() {
            content = content.child(div().flex_none().child(SharedString::from(&self.text[end..])));
        }
        row.child(content)
    }
}

fn over_note(viewer: &Viewer, source: &str, at: Point<Pixels>, window: &Window) -> bool {
    let position = xy(at);
    viewer.tool == Tool::Select && !viewer.space_down && viewer.drag.is_none() && !viewer.drawer
        && !viewer.dialogs().into_iter().any(|open| open)
        && viewer.viewport(window).contains(position)
        && viewer.scene.as_ref().and_then(|scene| Viewer::object_at(
            scene, viewer.camera, CanvasHit::Select { shapes: false }, viewer.edits.preview(), position,
        )).is_some_and(|object| object.id == source)
}

fn paint_link(
    link: &RowLink,
    label: SharedString,
    source: SharedString,
    tab_stop: bool,
    cx: &Context<Viewer>,
) -> impl IntoElement {
    div()
        .id(("note-link", link.label.start))
        .tab_index(0)
        .tab_stop(tab_stop)
        .role(Role::Link)
        .aria_label(label.clone())
        .flex_none()
        .cursor_pointer()
        .text_color(rgb(ACCENT))
        .underline()
        .focus_visible(|style| style.bg(rgb(HIGHLIGHT)))
        .child(label)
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
                    viewer.open_note_link(&source, &url, window, cx);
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
                        viewer.open_note_link(&source, &url, window, cx);
                    }
                    _ => {}
                }
            }
        }))
}

pub(super) fn paint(
    rows: &[Row], first: usize, visible: usize, height: f64, source: &str, cx: &Context<Viewer>,
) -> Div {
    let body = div()
        .relative()
        .h(pixels(height))
        .px_2()
        .overflow_hidden()
        .text_size(px(12.))
        .line_height(pixels(PREVIEW_LINE))
        .text_color(rgb(MUTED))
        .children(rows.iter().enumerate().skip(first).take(visible).map(|(index, row)| {
            row.paint(source, index, index == first, cx)
        }));
    if rows.len() <= visible {
        return body;
    }
    let thumb = (height * visible as f64 / rows.len() as f64).clamp(6., height);
    let top = (height - thumb) * first as f64 / (rows.len() - visible) as f64;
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
    fn malformed_easl_destinations_stay_local_but_code_and_other_links_are_literal() {
        let doc = Document::new(concat!(
            "``keep `[inline](easl:key/no)` literal`` [bad [key]](<easl:key/%GG> \"title\")\n",
            "`code starts\n[still code](easl:key/no)` [unsupported](easl:other/x)\n\n",
            "    [indented](easl:key/no)\n\n```\n[fenced](easl:object/no)\n```\n\n",
            r"\[escaped](easl:key/no) ![image](easl:key/no) [other](https://example.org)",
        ));
        let rows = doc.wrap(900);
        assert_eq!(linked_text(&rows), [("bad [key]", "easl:key/%GG"), ("unsupported", "easl:other/x")]);
        assert_eq!(rows[0].text.as_ref(), "``keep `[inline](easl:key/no)` literal`` bad [key]");
        assert!(rows.iter().any(|row| row.text.as_ref() == "[still code](easl:key/no)` unsupported"));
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
