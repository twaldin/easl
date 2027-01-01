use super::{Block, InlineLink, InlineRun, Target, content_links, destination, file_open, note_math};
use std::{collections::HashMap, ops::Range};

pub(in crate::viewer) const ITALIC: u8 = 1;
pub(in crate::viewer) const BOLD: u8 = 2;
pub(in crate::viewer) const STRIKE: u8 = 4;
pub(in crate::viewer) const CODE: u8 = 8;
/// What only says how the rest is written, and the name of a link: in the text as it is typed.
pub(in crate::viewer) const MARK: u8 = 16;
pub(in crate::viewer) const LINK: u8 = 32;

#[derive(Clone, Debug)]
pub(super) struct StyleRun {
    pub(super) at: Range<usize>,
    pub(super) style: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Align {
    #[default]
    Left,
    Center,
    Right,
}

pub(super) fn cells(text: &str) -> Option<Vec<&str>> {
    const MAX_COLUMNS: usize = 16;
    let text = text.trim_matches([' ', '\t']);
    if !text.contains('|') {
        return None;
    }
    let mut cells = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    let mut has_pipe = false;
    for (at, byte) in text.bytes().enumerate() {
        if byte == b'|' && !escaped {
            has_pipe = true;
            if at != 0 {
                cells.push(text[start..at].trim_matches([' ', '\t']));
                if cells.len() > MAX_COLUMNS {
                    return None;
                }
            }
            start = at + 1;
        }
        escaped = byte == b'\\' && !escaped;
    }
    if start != text.len() || start == 0 {
        cells.push(text[start..].trim_matches([' ', '\t']));
    }
    (has_pipe && !cells.is_empty() && cells.len() <= MAX_COLUMNS).then_some(cells)
}

pub(super) fn alignment(cell: &str) -> Option<Align> {
    let (left, right) = (cell.starts_with(':'), cell.ends_with(':'));
    let dashes = cell.strip_prefix(':').unwrap_or(cell);
    let dashes = dashes.strip_suffix(':').unwrap_or(dashes);
    if dashes.is_empty() || !dashes.bytes().all(|byte| byte == b'-') {
        return None;
    }
    Some(match (left, right) {
        (true, true) => Align::Center,
        (false, true) => Align::Right,
        _ => Align::Left,
    })
}

struct Delimiter {
    at: usize,
    mark: u8,
    width: usize,
    label: Option<usize>,
}

struct Edit {
    at: Range<usize>,
    style: u8,
    opening: bool,
    removed: usize,
}

// An opener can escape one tick; a closing run inside code is always literal.
fn code_ends(text: &str) -> HashMap<usize, usize> {
    let bytes = text.as_bytes();
    let mut ends = HashMap::new();
    let mut lengths = HashMap::new();
    let mut before = bytes.len();
    while let Some(last) = bytes[..before].iter().rposition(|&byte| byte == b'`') {
        let end = last + 1;
        let width = bytes[..end].iter().rev().take_while(|&&byte| byte == b'`').count();
        let start = end - width;
        let escaped = bytes[..start].iter().rev().take_while(|&&byte| byte == b'\\').count() % 2;
        if let Some(&close) = lengths.get(&(width - escaped)) {
            ends.insert(start + escaped, close);
        }
        lengths.insert(width, end);
        before = start;
    }
    ends
}

/// The marks of `text` around what they style, in their order.
fn edits(text: &str, links: &[InlineLink], math: &[InlineRun]) -> Vec<Edit> {
    let mut edits = Vec::new();
    if !text.contains(['*', '_', '~', '`', '\\']) {
        return edits;
    }
    let ends = code_ends(text);
    let mut delimiters: Vec<Delimiter> = Vec::new();
    let mut link = 0;
    let mut formula = 0;
    let mut at = 0;
    while let Some(offset) = text[at..].find(['*', '_', '~', '`', '\\']) {
        at += offset;
        while links.get(link).is_some_and(|link| link.label.end <= at) {
            link += 1;
        }
        while math.get(formula).is_some_and(|math| math.at.end <= at) {
            formula += 1;
        }
        let label = links.get(link).filter(|link| link.label.start <= at);
        if let Some(end) = math.get(formula).filter(|math| math.at.start <= at).map(|math| math.at.end)
            .or_else(|| label.filter(|link| matches!(link.target, Target::Literal)).map(|link| link.label.end))
        {
            at = end;
            continue;
        }
        let mark = text.as_bytes()[at];
        if mark == b'\\' {
            if text.as_bytes().get(at + 1).is_some_and(|byte| matches!(byte, b'*' | b'_' | b'~' | b'`' | b'\\' | b'|')) {
                edits.push(Edit { at: at..at + 1, style: 0, opening: false, removed: 0 });
                at += 2;
            } else {
                at += 1;
            }
            continue;
        }
        let start = at;
        let boundary = links.get(link).map_or(text.len(), |link| {
            if label.is_some() { link.label.end } else { link.label.start }
        });
        let width = text[start..boundary].bytes().take_while(|&byte| byte == mark).count();
        let end = start + width;
        at = end;
        if mark == b'`' {
            if let Some(&close) = ends.get(&start).filter(|&&close| match label {
                Some(label) => close <= label.label.end,
                None => links.get(link).is_none_or(|link| close <= link.label.start),
            }) && end < close - width
            {
                edits.push(Edit { at: start..end, style: CODE, opening: true, removed: 0 });
                edits.push(Edit { at: close - width..close, style: CODE, opening: false, removed: 0 });
                at = close;
            }
            continue;
        }
        // Longer runs stay literal, as do underscores within a word.
        if (mark == b'~' && width != 2) || width > 3 {
            continue;
        }
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        if mark == b'_' && before.is_some_and(char::is_alphanumeric) && after.is_some_and(char::is_alphanumeric) {
            continue;
        }
        let label = label.map(|_| link);
        let mut remaining = width;
        if before.is_some_and(|ch| !ch.is_whitespace()) {
            while let Some(index) = delimiters.iter().rposition(|open| {
                open.mark == mark && open.width <= remaining && open.label == label
            }) {
                let open = &delimiters[index];
                let style = if mark == b'~' { STRIKE } else { open.width as u8 };
                let close = end - remaining;
                edits.push(Edit { at: open.at..open.at + open.width, style, opening: true, removed: 0 });
                edits.push(Edit { at: close..close + open.width, style, opening: false, removed: 0 });
                remaining -= open.width;
                delimiters.truncate(index);
            }
        }
        if remaining > 0 && after.is_some_and(|ch| !ch.is_whitespace()) && delimiters.len() < 16 {
            delimiters.push(Delimiter { at: end - remaining, mark, width: remaining, label });
        }
    }
    edits.sort_unstable_by_key(|edit| edit.at.start);
    edits
}

/// The styles that the marks up to one of them leave open.
#[derive(Default)]
struct Open {
    depth: [u8; 4],
    style: u8,
}

impl Open {
    fn pass(&mut self, edit: &Edit) {
        for (i, depth) in self.depth.iter_mut().enumerate() {
            let bit = 1 << i;
            if edit.style & bit != 0 {
                if edit.opening {
                    *depth += 1;
                    self.style |= bit;
                } else {
                    *depth -= 1;
                    if *depth == 0 {
                        self.style &= !bit;
                    }
                }
            }
        }
    }
}

/// `line` as it is written, its marks with it: what each part of it, one after another, looks like.
/// In a `table` the bars are marks too.
pub(in crate::viewer) fn written(line: &str, table: bool) -> Vec<(Range<usize>, u8)> {
    if table && line.bytes().all(|byte| matches!(byte, b'|' | b'-' | b':' | b' ' | b'\t')) {
        return vec![(0..line.len(), MARK)];
    }
    // What is not read for marks: a formula, and where a link goes.
    let mut kept: Vec<InlineLink> = note_math::spans(line).into_iter()
        .map(|span| InlineLink { label: span.range, target: Target::Literal }).collect();
    let mut names = Vec::new();
    for (at, _) in line.match_indices("](") {
        let Some(open) = line[..at].rfind('[').filter(|&open| names.last().is_none_or(|name: &Range<usize>| name.end < open)) else {
            continue;
        };
        if let Some((_, len)) = destination(&line[at + 1..]) {
            names.push(open..at);
            kept.push(InlineLink { label: at..at + 1 + len, target: Target::Literal });
        }
    }
    kept.sort_unstable_by_key(|link| link.label.start);
    let mut reached = 0;
    kept.retain(|link| link.label.start >= reached && { reached = link.label.end; true });
    let mut runs = Vec::new();
    let mut push = |range: Range<usize>, style: u8| {
        let mut from = range.start;
        let marks = kept.iter().map(|link| (link.label.clone(), if line.as_bytes()[link.label.start] == b'$' { CODE } else { MARK }))
            .chain(names.iter().map(|name| (name.start..name.start + 1, MARK)));
        let mut marks: Vec<_> = marks.filter(|(at, _)| at.start < range.end && range.start < at.end).collect();
        if table {
            marks.extend(line[range.clone()].match_indices('|').map(|(at, _)| (range.start + at..range.start + at + 1, MARK)));
        }
        marks.sort_unstable_by_key(|(at, _)| at.start);
        for (at, mark) in marks.into_iter().chain([(range.end..range.end, 0)]) {
            let linked = names.iter().any(|name| name.start < from && from < name.end);
            if from < at.start {
                runs.push((from..at.start, style | if linked { LINK } else { 0 }));
            }
            let end = at.end.min(range.end);
            if from < end && at.start < end {
                runs.push((at.start.max(from)..end, mark));
            }
            from = from.max(end);
        }
    };
    let mut open = Open::default();
    let mut start = 0;
    for edit in edits(line, &kept, &[]) {
        push(start..edit.at.start, open.style);
        push(edit.at.clone(), MARK);
        open.pass(&edit);
        start = edit.at.end;
    }
    push(start..line.len(), open.style);
    runs
}

pub(super) fn format(block: &mut Block) {
    let text = &*block.text;
    let mut edits = edits(text, &block.links, &block.math);
    if edits.is_empty() {
        return;
    }
    let mut shown = String::with_capacity(text.len());
    let mut start = 0;
    let mut open = Open::default();
    let mut removed = 0;
    for edit in &mut edits {
        append(text, start..edit.at.start, open.style, &mut shown, &mut block.styles);
        open.pass(edit);
        removed += edit.at.len();
        edit.removed = removed;
        start = edit.at.end;
    }
    append(text, start..text.len(), open.style, &mut shown, &mut block.styles);
    let shift = |range: &mut Range<usize>| {
        for at in [&mut range.start, &mut range.end] {
            let next = edits.partition_point(|edit| edit.at.end <= *at);
            let removed = next.checked_sub(1).map_or(0, |i| edits[i].removed);
            let partial = edits.get(next).map_or(0, |edit| at.saturating_sub(edit.at.start));
            *at -= removed + partial;
        }
    };
    for link in &mut block.links {
        shift(&mut link.label);
    }
    for math in &mut block.math {
        shift(&mut math.at);
    }
    block.text = shown.into_boxed_str();
}

fn append(text: &str, at: Range<usize>, style: u8, shown: &mut String, runs: &mut Vec<StyleRun>) {
    if at.is_empty() {
        return;
    }
    let start = shown.len();
    shown.push_str(&text[at]);
    if style != 0 {
        if let Some(last) = runs.last_mut().filter(|last| last.at.end == start && last.style == style) {
            last.at.end = shown.len();
        } else {
            runs.push(StyleRun { at: start..shown.len(), style });
        }
    }
}

pub(super) fn bare_links(block: &mut Block, partial: bool) {
    let code_block = block.kind == super::NoteKind::Code;
    if !block.text.contains(':') && (code_block || !block.text.contains('.')) {
        return;
    }
    let text = &*block.text;
    let mut math = block.math.iter().map(|run| &run.at).peekable();
    let mut explicit = block.links.iter().map(|link| &link.label).peekable();
    let mut additions = Vec::new();
    let cutoff = partial.then(|| block.text.rfind(char::is_whitespace).unwrap_or(0));
    let mut recognize = |range: Range<usize>, code| {
        let part = &text[range];
        let media = (code && file_open::media_link(part)).then_some(part);
        for target in media.into_iter().chain(content_links::links(part, code)) {
            let start = target.as_ptr() as usize - text.as_ptr() as usize;
            let label = start..start + target.len();
            if cutoff.is_some_and(|cutoff| label.end > cutoff) {
                continue;
            }
            if !overlaps(&mut explicit, &label) && !overlaps(&mut math, &label) {
                additions.push(InlineLink { label, target: Target::Link(target.into()) });
            }
        }
    };
    if code_block {
        recognize(0..text.len(), true);
    } else {
        let mut end = 0;
        for run in block.styles.iter().filter(|run| run.style & CODE != 0) {
            recognize(end..run.at.start, false);
            recognize(run.at.clone(), true);
            end = run.at.end;
        }
        recognize(end..text.len(), false);
    }
    if !additions.is_empty() {
        block.links.extend(additions);
        block.links.sort_unstable_by_key(|link| link.label.start);
    }
}

fn overlaps<'a>(ranges: &mut std::iter::Peekable<impl Iterator<Item = &'a Range<usize>>>, label: &Range<usize>) -> bool {
    while ranges.peek().is_some_and(|range| range.end <= label.start) {
        ranges.next();
    }
    ranges.peek().is_some_and(|range| range.start < label.end)
}
