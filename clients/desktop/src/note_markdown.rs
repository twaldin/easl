use super::{MONO, PREVIEW_LINE, pixels};
use crate::palette::{HAIRLINE, INK, MUTED, OUTLINE, PANEL};
use easl_desktop::{BodyFont, NoteKind, note_lines};
use gpui::{Div, FontWeight, SharedString, div, prelude::*, px, rgb, rgba};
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
    kind: NoteKind,
    quotes: u8,
    list_columns: u8,
    marker: Marker,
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
        let mut blocks: Vec<Block> = Vec::new();
        let mut remaining = MAX_BYTES;
        let mut shows = false;
        for line in note_lines(bounded_prefix(markdown, MAX_BYTES)) {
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
            let (text, cut) = normalized(line.text, line.spaces, line.kind, remaining);
            remaining -= text.len();
            shows |= !text.trim().is_empty() || marker.len != 0 || line.kind == NoteKind::Rule;
            blocks.push(Block { text, kind: line.kind, quotes, list_columns, marker });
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
                kind: NoteKind::Prose,
                inset: Inset::default(),
                marker: Marker::default(),
                footer: true,
            });
        }
        rows
    }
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

fn normalized(text: &str, spaces: usize, kind: NoteKind, limit: usize) -> (Box<str>, bool) {
    if spaces == 0 && !text.contains(['\t', '\u{2028}', '\u{2029}']) {
        let prefix = bounded_prefix(text, limit);
        return (prefix.into(), prefix.len() < text.len());
    }
    let mut out = String::with_capacity((spaces + text.len()).min(limit));
    out.extend(std::iter::repeat_n(' ', spaces.min(limit)));
    if spaces > limit {
        return (out.into(), true);
    }
    let mut column = spaces;
    for c in text.chars() {
        let (c, count) = match c {
            '\t' => (' ', 4 - column % 4),
            '\u{2028}' | '\u{2029}' if kind == NoteKind::Code => ('�', 1),
            '\u{2028}' | '\u{2029}' => (' ', 1),
            _ => (c, 1),
        };
        if out.len() + count * c.len_utf8() > limit {
            return (before_last_cluster(&out).into(), true);
        }
        column += count;
        out.extend(std::iter::repeat_n(c, count));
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
pub(super) struct Row {
    text: SharedString,
    kind: NoteKind,
    inset: Inset,
    marker: Marker,
    footer: bool,
}

impl Row {
    pub(super) fn is_footer(&self) -> bool {
        self.footer
    }

    fn paint(&self) -> Div {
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
        row.child(content.child(self.text.clone()))
    }
}

pub(super) fn paint(rows: &[Row], first: usize, visible: usize, height: f64) -> Div {
    let body = div()
        .relative()
        .h(pixels(height))
        .px_2()
        .overflow_hidden()
        .text_size(px(12.))
        .line_height(pixels(PREVIEW_LINE))
        .text_color(rgb(MUTED))
        .children(rows.iter().skip(first).take(visible).map(Row::paint));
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
