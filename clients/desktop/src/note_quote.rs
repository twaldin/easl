//! The code of a file that a fence of a note quotes: a line that says where it is, which opens it, and under that
//! its lines as they are in the file now, or a proposal as a diff against them.

use super::{Art, Block, Fence, Inset, Marker, Row, RowLink, Rows, note_style};
use super::super::code_syntax::Language;
use crate::palette::{ACCENT, ADDED_MARK, INK, MUTED, REMOVED_MARK, STALE};
use easl_desktop::{FileLines, NoteExcerpt, NoteKind, quoted_file};
use std::{ops::Range, sync::Arc};
use unicode_segmentation::UnicodeSegmentation;

/// A fence that names a file.
#[derive(Clone, Debug)]
pub(super) struct Quote {
    pub(super) info: Box<str>,
    /// How many fences before it have the same info string.
    pub(super) nth: usize,
    /// The text that the note has for it.
    pub(super) stored: Arc<str>,
    pub(super) excerpt: Option<Arc<NoteExcerpt>>,
}

/// How a line of code is drawn.
#[derive(Debug)]
pub(super) struct Line {
    /// How much of its text is its number, and its sign.
    lead: usize,
    /// `+` or `-` in a diff.
    pub(super) sign: Option<u8>,
    /// It is not in the file any more.
    gone: bool,
    language: Language,
}

type Colors = Vec<(Range<usize>, u32)>;

impl Line {
    /// The parts of `text`, which it is the look of, that have a color each.
    pub(super) fn colors(&self, text: &str) -> Colors {
        let mut colors = vec![(0..self.lead, MUTED)];
        if self.gone {
            colors.push((self.lead..text.len(), MUTED));
            return colors;
        }
        if let Some(sign) = self.sign {
            colors.push((self.lead - 2..self.lead, if sign == b'+' { ADDED_MARK } else { REMOVED_MARK }));
            colors[0].0.end -= 2;
        }
        let mut end = self.lead;
        self.language.tokens(&text[self.lead..], |token, color| {
            let token = token.start + self.lead..token.end + self.lead;
            colors.push((end..token.start, INK));
            end = token.end;
            colors.push((token, color));
        });
        colors.push((end..text.len(), INK));
        colors.retain(|(range, _)| !range.is_empty());
        colors
    }
}

impl Quote {
    /// The one that `info` opens after `blocks`, with the text `stored`.
    pub(super) fn new(info: &str, stored: String, blocks: &[Block]) -> Self {
        let nth = blocks.iter().filter(|block| matches!(&block.fence, Some(Fence::Quote(before)) if *before.info == *info)).count();
        Self { info: info.into(), nth, stored: stored.into(), excerpt: None }
    }

    /// Adds its rows. Returns whether all of them had room.
    pub(super) fn lay(&self, rows: &mut Rows, inset: Inset, marker: Marker) -> bool {
        let stored = self.stored.strip_suffix('\n').unwrap_or(&self.stored);
        let excerpt = self.excerpt.as_deref();
        let file = excerpt.map_or_else(|| quoted_file(&self.info), |excerpt| excerpt.path.as_deref());
        let over = !stored.is_empty() || excerpt.is_some_and(|excerpt| excerpt.range.is_some() || !excerpt.lines.is_empty());
        let captioned = match excerpt {
            Some(excerpt) => caption(rows, inset, marker, excerpt, over),
            // The host has not said yet what is there, or is one that does not.
            None => {
                let place = file.unwrap_or_default();
                let colors = Box::new([(0..place.len(), MUTED)]);
                rows.push(NoteKind::Code, inset, marker, place.to_owned().into(), Art::Caption { colors, over })
            }
        };
        if !captioned {
            return false;
        }
        let file = file.map(|file| file.rsplit_once('#').map_or(file, |(path, _)| path));
        let mut line = |number: Option<usize>, digits: usize, sign: Option<u8>, text: &str, gone| {
            let mut shown = String::new();
            if digits > 0 {
                shown = number.map_or_else(|| " ".repeat(digits), |number| format!("{number:>digits$}")) + "  ";
            }
            if let Some(sign) = sign {
                shown.extend([char::from(sign), ' ']);
            }
            let line = Line {
                lead: shown.len(), sign: sign.filter(|sign| *sign != b' '), gone,
                language: file.map_or(Language::Plain, Language::of),
            };
            shown.push_str(text);
            let (look, widths) = (inset.style(NoteKind::Code), Arc::clone(&rows.widths));
            cut(&mut shown, line.lead, inset.room.into(), |cluster| widths.of(cluster, &look, true, 0, false));
            rows.push(NoteKind::Code, inset, Marker::default(), shown.into(), Art::Line(line))
        };
        let Some(excerpt) = excerpt.filter(|excerpt| excerpt.range.is_some() || !excerpt.propose && !excerpt.lines.is_empty()) else {
            let gone = excerpt.is_some_and(|excerpt| !excerpt.propose);
            return stored.is_empty() || stored.split('\n').all(|text| line(None, 0, None, text, gone));
        };
        let whole = if let Some(range) = excerpt.range {
            let digits = range.end.to_string().len();
            let mut number = range.start;
            match &excerpt.diff {
                Some(diff) => diff.iter().filter(|text| !text.is_empty()).all(|text| {
                    let sign = text.as_bytes()[0];
                    let at = (sign != b'+').then_some(number);
                    number += usize::from(at.is_some());
                    line(at, digits, Some(sign), &text[1..], false)
                }),
                None => excerpt.lines.iter().all(|text| {
                    number += 1;
                    line(Some(number - 1), digits, None, text, false)
                }),
            }
        } else {
            excerpt.lines.iter().all(|text| line(None, 0, None, text, true))
        };
        whole && (excerpt.more == 0 || {
            let text = format!("… {} more lines", excerpt.more);
            let colors = Box::new([(0..text.len(), MUTED)]);
            rows.push(NoteKind::Code, inset, Marker::default(), text.into(), Art::Caption { colors, over: false })
        })
    }
}

/// Where the code is, which is a link to it, and what is to say of that. It is `over` rows of code, or alone.
fn caption(rows: &mut Rows, inset: Inset, marker: Marker, excerpt: &NoteExcerpt, over: bool) -> bool {
    let lines = |lines: FileLines| if lines.start == lines.end { lines.start.to_string() } else { format!("{}-{}", lines.start, lines.end) };
    let mut parts: Vec<(String, u32)> = Vec::new();
    if excerpt.propose {
        parts.push(("Proposed change".into(), INK));
    }
    let place = excerpt.path.as_ref().map(|path| {
        parts.push((excerpt.range.map_or_else(|| path.clone(), |range| format!("{path}:{}", lines(range))), ACCENT));
        parts.len() - 1
    });
    let details = [
        excerpt.symbol.as_ref().map(|symbol| format!("symbol {symbol}")),
        excerpt.commit.as_ref().map(|commit| format!("@{commit}")),
        excerpt.written.map(|written| format!("was L{}", lines(written))),
        excerpt.applied().then(|| "✓ applied".to_owned()),
    ];
    parts.extend(details.into_iter().flatten().map(|text| (text, MUTED)));
    parts.extend(excerpt.reason.as_ref().map(|reason| (format!("stale: {reason}"), STALE)));

    let (look, widths) = (note_style::CAPTION, Arc::clone(&rows.widths));
    let width = |cluster: &str| widths.of(cluster, &look, false, 0, false);
    let room = f32::from(inset.room);
    let wide = |text: &str| text.graphemes(true).map(width).sum::<f32>();
    let excess = parts.iter().map(|(text, _)| wide(text)).sum::<f32>() + (parts.len() - 1) as f32 * wide(" · ") - room;
    if excess > 0. && let Some(place) = place {
        // The name of the file and its lines say more than the folders do.
        let text = &mut parts[place].0;
        let name = text.rfind('/').map_or(0, |at| at + 1);
        let mut saved = -width("…");
        let cut = text[..name].char_indices().find_map(|(at, c)| {
            let enough = saved >= excess;
            saved += width(c.encode_utf8(&mut [0; 4]));
            enough.then_some(at)
        });
        if name > 1 {
            text.replace_range(..cut.unwrap_or(name - 1), "…");
        }
    }
    let mut text = String::new();
    let mut colors = Vec::new();
    for (index, (part, color)) in parts.iter().enumerate() {
        if index > 0 {
            colors.push((text.len()..text.len() + " · ".len(), MUTED));
            text.push_str(" · ");
        }
        colors.push((text.len()..text.len() + part.len(), *color));
        text.push_str(part);
    }
    if let Some(end) = cut(&mut text, 0, room, width) {
        let at = |at| if at > end { text.len() } else { at };
        for (range, _) in &mut colors {
            *range = at(range.start)..at(range.end);
        }
    }
    colors.retain(|(range, _)| !range.is_empty());
    let link = place.and(excerpt.path.as_ref()).and_then(|path| {
        let (label, _) = colors.iter().find(|(_, color)| *color == ACCENT)?;
        let place = excerpt.range.map_or_else(|| "1".into(), lines);
        Some(RowLink { label: label.clone(), url: format!("{path}:{place}").into(), continuation: false })
    });
    // Of no use where there is no file.
    let links = link.filter(|_| excerpt.range.is_some() || excerpt.file.is_some()).into_iter().collect();
    rows.push_full(NoteKind::Code, inset, marker, text.into(), Art::Caption { colors: colors.into(), over }, (links, Box::default()))
}

/// Ends `text` in an ellipsis if it is wider than `room`, but not in its first `keep` bytes. Returns where.
fn cut(text: &mut String, keep: usize, room: f32, width: impl Fn(&str) -> f32) -> Option<usize> {
    let (mut used, mut end) = (0., keep);
    let most = room - width("…");
    for (at, cluster) in text.grapheme_indices(true) {
        used += width(cluster);
        if at < keep {
            continue;
        }
        if used <= most {
            end = at + cluster.len();
        } else if used > room + 0.01 {
            text.truncate(end);
            text.push('…');
            return Some(end);
        }
    }
    None
}

/// The signs of `rows`, over as many as follow each other with the same.
pub(super) fn signs(rows: &[Row]) -> impl Iterator<Item = (&[Row], u8)> {
    let sign = |row: &Row| if let Art::Line(line) = &row.art { line.sign } else { None };
    rows.chunk_by(move |a, b| sign(a) == sign(b) && a.slots.end == b.slots.start).filter_map(move |run| Some((run, sign(&run[0])?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::Document;
    use serde_json::{Value, json};

    const INFO: &str = "rs file=src/deep/run.rs#L9-11";

    fn rows(markdown: &str, width: u16, fences: Value) -> Vec<Row> {
        let mut document = Document::new(markdown);
        document.quote(&serde_json::from_value::<Vec<NoteExcerpt>>(fences).unwrap().into_iter().map(Arc::new).collect::<Vec<_>>());
        document.wrap(width)
    }

    fn texts(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|row| &*row.text).collect()
    }

    fn fence(info: &str, body: &str) -> String {
        format!("```{info}\n{body}```\n")
    }

    #[test]
    fn a_fence_shows_the_lines_of_its_file_and_a_link_to_where_they_are_now() {
        let found = json!([{
            "info": INFO, "propose": false, "state": "relocated", "path": "src/deep/run.rs", "file": "/b/src/deep/run.rs",
            "range": {"start": 99, "end": 100}, "written": {"start": 9, "end": 10}, "lines": ["fn run() {", "}"], "more": 3,
        }]);
        let rows = rows(&fence(INFO, "old\n"), 600, found);
        assert_eq!(texts(&rows), [
            "src/deep/run.rs:99-100 · was L9-10", " 99  fn run() {", "100  }", "… 3 more lines",
        ]);
        assert_eq!(rows[0].links[0].url, "src/deep/run.rs:99-100");
        assert_eq!(&rows[0].text[rows[0].links[0].label.clone()], "src/deep/run.rs:99-100");
    }

    #[test]
    fn a_proposal_is_a_diff_with_the_numbers_of_the_file() {
        let info = "rs file=a.rs#L4-5 propose";
        let found = json!([{
            "info": info, "propose": true, "state": "live", "path": "a.rs", "range": {"start": 4, "end": 5},
            "diff": [" one", "-two", "+2", "+3"],
        }]);
        let rows = rows(&fence(info, "one\n2\n3\n"), 600, found);
        assert_eq!(texts(&rows), ["Proposed change · a.rs:4-5", "4    one", "5  - two", "   + 2", "   + 3"]);
        let signs: Vec<_> = signs(&rows).map(|(run, sign)| (run.len(), sign)).collect();
        assert_eq!(signs, [(1, b'-'), (2, b'+')]);
    }

    #[test]
    fn code_that_is_gone_shows_as_it_was_and_says_so() {
        let lost = |lines: &[&str]| json!([{
            "info": INFO, "propose": false, "state": "stale", "path": "src/deep/run.rs", "reason": "lines 9-11 no longer contain \"fn run\"",
            "lines": lines,
        }]);
        let says = "src/deep/run.rs · stale: lines 9-11 no longer contain \"fn run\"";
        assert_eq!(texts(&rows(&fence(INFO, "stored\n"), 900, lost(&[]))), [says, "stored"]);
        assert_eq!(texts(&rows(&fence(INFO, "stored\n"), 900, lost(&["last seen"]))), [says, "last seen"]);
        // A host that does not know of excerpts.
        assert_eq!(texts(&rows(&fence(INFO, "stored\n"), 900, json!([]))), ["src/deep/run.rs#L9-11", "stored"]);
        assert_eq!(texts(&rows(&fence(INFO, ""), 900, json!([]))), ["src/deep/run.rs#L9-11"]);
    }

    #[test]
    fn two_proposals_for_the_same_lines_keep_their_own() {
        let info = "rs file=a.rs#L4 propose";
        let found = |new: &str| json!({
            "info": info, "propose": true, "state": "live", "path": "a.rs", "range": {"start": 4, "end": 4}, "diff": [format!("+{new}")],
        });
        let rows = rows(&(fence(info, "a\n") + "\nor\n\n" + &fence(info, "b\n")), 600, json!([found("a"), found("b")]));
        assert_eq!(texts(&rows).into_iter().filter(|text| text.contains('+')).collect::<Vec<_>>(), ["   + a", "   + b"]);
    }

    #[test]
    fn a_narrow_note_keeps_the_name_of_the_file_and_cuts_lines_between_characters() {
        let found = json!([{
            "info": INFO, "propose": true, "state": "stale", "path": "src/deep/run.rs", "symbol": "läuft", "range": {"start": 9, "end": 9},
            "reason": "é…é…é", "diff": ["-let ü = \"日本語日本語\"; // 👩‍💻👩‍💻"],
        }]);
        let shown = |width| rows(&fence(INFO, ""), width, found.clone());
        assert!(texts(&shown(230))[0].starts_with("Proposed change · …/run.rs:9 · "), "{:?}", texts(&shown(230)));
        for width in 1..500 {
            for row in shown(width) {
                let colors = match &row.art {
                    Art::Caption { colors, .. } => colors.to_vec(),
                    Art::Line(line) => line.colors(&row.text),
                    _ => panic!("{row:?}"),
                };
                let mut end = 0;
                for (range, _) in colors {
                    assert_eq!(range.start, end, "{width}");
                    end = row.text[range.clone()].len() + range.start;
                }
                assert_eq!(end, row.text.len(), "{width}");
            }
        }
    }
}
