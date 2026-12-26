use super::file_open::{CODE, media_link, page};
use super::{BODY_ZOOM, CanvasHit, Tool, Viewer, xy};
use easl_desktop::{BoardObject, CodeRef, EditAction, Frame, Kind};
use gpui::{Context, Pixels, Point, Window};
use std::borrow::Cow;

const DIAGNOSTIC: &[char] = &[':', '.', ',', ';', '!', '*', '~'];

pub(super) fn web(target: &str) -> bool {
    target
        .strip_prefix("https://")
        .or_else(|| target.strip_prefix("http://"))
        .is_some_and(|host| !host.is_empty() && !host.contains(char::is_whitespace))
}

pub(super) fn file_line(target: &str) -> Option<(&str, usize)> {
    let (path, line) = explicit_file_line(target)?;
    (path.contains(['/', '\\', '.']) || path.starts_with(|c: char| c.is_ascii_uppercase()))
        .then_some((path, line))
}

pub(super) fn explicit_file_line(target: &str) -> Option<(&str, usize)> {
    let (path, line) = code_location(target)?;
    (line > 0
        && !web(path)
        && !path.is_empty()
        && !path.contains(['\0', '\n', '\r']) && !path.contains("::"))
    .then_some((path, line))
}

fn link_boundary(c: char) -> bool {
    c.is_whitespace() || matches!(c, '<' | '>')
}

/// Links in plain terminal or note text. Leave sentence punctuation and enclosing markup out.
pub(super) fn links(text: &str, code: bool) -> impl Iterator<Item = &str> {
    let (code_text, plain_text) = if code { (text, "") } else { ("", text) };
    let mut scan = CodeScan { rest: code_text, ..CodeScan::default() };
    let mut angles = AngleMates { text: code_text, ..AngleMates::default() };
    let code = std::iter::from_fn(move || {
        if scan.rest.is_empty() { return None; }
        let mut links = Vec::new();
        let mut angle_destination = |tail| angles.destination(tail);
        let (single, target) = scan.step(&mut angle_destination, &mut links);
        if let Some(target) = target { markdown_links(target, angle_destination, &mut links); }
        Some(single.into_iter().chain(links))
    }).flatten();
    let plain = plain_text.split(|c| link_boundary(c) || matches!(c, '"' | '\'' | '`'))
        .filter_map(|word| {
            if !word.contains([':', '.']) { return None; }
            let mut target = word.trim_start_matches(['(', '[', '{', '*', '~']).trim_end_matches(DIAGNOSTIC);
            if target.ends_with([')', ']', '}']) {
                let mut excess = [0isize; 3];
                for b in target.bytes() {
                    match b {
                        b'(' => excess[0] -= 1, b')' => excess[0] += 1,
                        b'[' => excess[1] -= 1, b']' => excess[1] += 1,
                        b'{' => excess[2] -= 1, b'}' => excess[2] += 1,
                        _ => {}
                    }
                }
                target = target.trim_end_matches(|c| {
                    let n = &mut excess[match c { ')' => 0, ']' => 1, '}' => 2, _ => return false }];
                    *n -= 1;
                    *n >= 0
                });
            }
            let target = target.trim_end_matches(DIAGNOSTIC);
            (web(target) || file_line(target).is_some() || media_link(target)).then_some(target)
        });
    code.chain(plain)
}

fn code_word(text: &str) -> (&str, &str) {
    let mut escaped = false;
    let end = text.find(|c: char| {
        let boundary = c.is_whitespace() || (!escaped && matches!(c, '<' | '>'));
        escaped = c == '\\' && !escaped;
        boundary
    }).unwrap_or(text.len());
    text.split_at(end)
}

#[derive(Default)]
struct CodeScan<'a> {
    rest: &'a str,
    label_depth: usize,
    java_frame: bool,
    quote_retry: Option<(&'a str, usize)>,
}

impl<'a> CodeScan<'a> {
    fn step(
        &mut self, angle_destination: impl FnMut(&'a str) -> Option<(MarkdownTarget<'a>, &'a str)>,
        links: &mut Vec<&'a str>,
    ) -> (Option<&'a str>, Option<MarkdownTarget<'a>>) {
        let (word, mut tail) = code_word(self.rest);
        let token = word.trim_end_matches(DIAGNOSTIC);
        let result = if !token.contains(':') && !token.contains(['[', ']']) {
            (None, None)
        } else if token.contains([',', ';', '"', '\'', '`', '(', '[', ']', '{']) {
            (None, code_list(token, &mut tail, &mut self.label_depth, self.java_frame, angle_destination, links))
        } else {
            (CodePath::default().link(token, 0, token.len(), &[]), None)
        };
        let boundary = (tail.len() == self.rest.len() - word.len()).then(|| tail.chars().next()).flatten();
        if !word.is_empty() { self.java_frame = word == "at"; }
        if let Some(c) = boundary { tail = &tail[c.len_utf8()..]; }
        if boundary.is_none_or(|c| matches!(c, '\r' | '\n' | '<' | '>')) {
            (self.label_depth, self.java_frame) = (0, false);
        }
        self.rest = tail;
        result
    }
}

fn separator(byte: u8) -> bool {
    matches!(byte, b',' | b';')
}

fn value_start(prefix: &[u8]) -> bool {
    prefix.last().is_none_or(|&b| matches!(b, b'(' | b'[' | b'{') || separator(b))
}

fn identifier_value(mut prefix: &[u8], qualified: bool, mut java_frame: bool) -> bool {
    let mut dotted = false;
    let symbol = |b| b == b'_' || (qualified && b == b'$');
    loop {
        let start = prefix.iter().rposition(|&b| !b.is_ascii_alphanumeric() && !symbol(b))
            .map_or(0, |i| i + 1);
        if !prefix.get(start).is_some_and(|&b| b.is_ascii_alphabetic() || symbol(b)) {
            return false;
        }
        prefix = &prefix[..start];
        if !qualified || value_start(prefix) { return value_start(prefix); }
        if let Some(qualifier) = prefix.strip_suffix(b".") {
            (prefix, dotted) = (qualifier, true);
        } else if let Some(qualifier) = prefix.strip_suffix(b"::") {
            if value_start(qualifier) { return true; }
            (prefix, java_frame) = (qualifier, false);
        } else {
            return java_frame && dotted && prefix.strip_suffix(b"/").is_some_and(java_qualifier);
        }
    }
}

fn java_qualifier(prefix: &[u8]) -> bool {
    let start = prefix.iter().rposition(|b| !b.is_ascii_alphanumeric() && !b"._$@+-/".contains(b)).map_or(0, |i| i + 1);
    let module = &prefix[start..];
    value_start(&prefix[..start]) && !module.is_empty() && module[0] != b'/'
        && module.iter().filter(|&&b| b == b'/').take(2).count() <= 1
}

fn assignment_value(prefix: &[u8]) -> bool {
    prefix.strip_suffix(b"=").is_some_and(|name| identifier_value(name, false, false))
}

// Each digit run can be visited only from its own preceding colon.
fn postfix_end(bytes: &[u8], at: usize) -> usize {
    let Some(tail) = bytes[at..].strip_prefix(b":") else { return at; };
    let digits = tail.strip_prefix(b"+").unwrap_or(tail);
    let count = digits.iter().take_while(|b| b.is_ascii_digit()).count();
    if count == 0 { at } else { bytes.len() - digits.len() + count }
}

fn code_mates(bytes: &[u8], label_depth: &mut usize) -> (Vec<u32>, Option<usize>, u32) {
    let mut mates = vec![0; bytes.len()];
    let mut nearest = [0; 3];
    for (i, &b) in bytes.iter().enumerate().rev() {
        let kind = match b { b'\'' => 0, b'"' => 1, b'`' => 2, _ => continue };
        if nearest[kind] != 0 && (value_start(&bytes[..i]) || assignment_value(&bytes[..i])) {
            mates[i] = nearest[kind];
        }
        let after = postfix_end(bytes, i + 1);
        if bytes.get(after).is_none_or(|&b| separator(b) || matches!(b, b')' | b']' | b'}')) {
            nearest[kind] = i as u32;
        }
    }

    let mut continued = *label_depth != 0;
    let mut markdown = None;
    let mut top = 0;
    let mut i = 0;
    while i < bytes.len() {
        if mates[i] as usize > i {
            i = mates[i] as usize + 1;
            continue;
        }
        match bytes[i] {
            b'[' if *label_depth != 0 || value_start(&bytes[..i]) => *label_depth += 1,
            b']' if *label_depth != 0 => {
                *label_depth -= 1;
                if *label_depth == 0 && std::mem::take(&mut continued) && bytes.get(i + 1) == Some(&b'(') {
                    markdown = Some(i + 1);
                }
            }
            _ => {}
        }
        pair_bracket(bytes, &mut mates, i, &mut top);
        i += 1;
    }
    (mates, markdown, top)
}

fn bracket_pair(open: u8, close: u8) -> bool {
    matches!((open, close), (b'(', b')') | (b'[', b']') | (b'{', b'}'))
}

// Pending openers link backward; matched openers point forward.
fn pair_bracket(bytes: &[u8], mates: &mut [u32], i: usize, top: &mut u32) {
    match bytes[i] {
        b'(' | b'[' | b'{' => {
            mates[i] = *top;
            *top = i as u32 + 1;
        }
        close if *top != 0 && bracket_pair(bytes[(*top - 1) as usize], close) => {
            let open = (*top - 1) as usize;
            *top = mates[open];
            mates[open] = i as u32;
            mates[i] = open as u32 + 1;
        }
        _ => {}
    }
}

fn horizontal(text: &str) -> &str {
    text.trim_start_matches(|c: char| c.is_whitespace() && !matches!(c, '\r' | '\n'))
}

fn markdown_delimiters(text: &str) -> impl Iterator<Item = (usize, u8)> + '_ {
    let mut escaped = false;
    text.bytes().enumerate().filter(move |&(_, b)| {
        if matches!(b, b'\r' | b'\n') {
            escaped = false;
            return true;
        }
        if std::mem::take(&mut escaped) { return false; }
        escaped = b == b'\\';
        !escaped
    })
}

struct MarkdownTarget<'a> {
    text: &'a str,
    nested: bool,
}

struct AnglePair {
    open: usize,
    close: usize,
    bare_child: bool,
}

#[derive(Default)]
struct AngleMates<'a> {
    text: &'a str,
    pairs: Vec<AnglePair>,
    next: usize,
}

impl<'a> AngleMates<'a> {
    fn destination(&mut self, tail: &'a str) -> Option<(MarkdownTarget<'a>, &'a str)> {
        let start = tail.as_ptr() as usize - self.text.as_ptr() as usize;
        if self.pairs.is_empty() {
            let (i, b) = markdown_delimiters(&tail[1..]).find(|&(_, b)| matches!(b, b'<' | b'>' | b'\r' | b'\n'))?;
            match b {
                b'>' if !tail[1..i + 1].contains("](") => {
                    return Some((MarkdownTarget { text: &tail[1..i + 1], nested: false }, &tail[i + 2..]));
                }
                b'<' | b'>' => self.index(start),
                _ => return None,
            }
        }
        while self.pairs.get(self.next).is_some_and(|pair| pair.open < start) {
            self.next += 1;
        }
        let &AnglePair { open, close, bare_child } = self.pairs.get(self.next)?;
        if open != start || close == 0 || close - open >= tail.len() { return None; }
        let nested = bare_child || self.pairs.get(self.next + 1).is_some_and(|pair| pair.open < close);
        let end = close - open;
        Some((MarkdownTarget { text: &tail[1..end], nested }, &tail[end + 1..]))
    }

    // Index once in source order. Parsed Markdown titles can hide angles.
    fn index(&mut self, start: usize) {
        let mut opens = Vec::<(usize, bool)>::new();
        let mut rest = &self.text[start..];
        let mut label_depth = 0;
        let mut link_angle = None;
        let mut links = Vec::new();
        while !rest.is_empty() {
            let (word, mut tail) = code_word(rest);
            if let Some(&(open, _)) = opens.last() && word.contains(['[', ']']) {
                let target = code_list(word.trim_end_matches(DIAGNOSTIC), &mut tail, &mut label_depth, false, |angle| {
                    link_angle = Some(angle.as_ptr());
                    None
                }, &mut links);
                links.clear();
                if let Some(target) = target {
                    if !self.pairs[open].bare_child && target.text.contains(':') {
                        // A bare destination has no angle delimiters to index.
                        markdown_links(target, |_| None, &mut links);
                        self.pairs[open].bare_child = !links.is_empty();
                        links.clear();
                    }
                    (rest, label_depth) = (tail, 0);
                    continue;
                }
            }
            let Some(boundary) = tail.chars().next() else { break; };
            rest = &tail[boundary.len_utf8()..];
            let i = self.text.len() - tail.len();
            match boundary {
                '<' => {
                    opens.push((self.pairs.len(), link_angle.take() == Some(tail.as_ptr())));
                    self.pairs.push(AnglePair { open: i, close: 0, bare_child: false });
                }
                '>' => {
                    if let Some((open, link)) = opens.pop() {
                        self.pairs[open].close = i;
                        if link && !opens.is_empty() {
                            rest = markdown_end(rest).unwrap_or(rest);
                        }
                    }
                }
                '\r' | '\n' => opens.clear(),
                _ => continue,
            }
            label_depth = 0;
        }
    }
}

fn markdown_extra<'a>(
    bare: &'a str, tail: &'a str,
    angle_destination: impl FnOnce(&'a str) -> Option<(MarkdownTarget<'a>, &'a str)>,
) -> Option<(MarkdownTarget<'a>, &'a str)> {
    let padded = horizontal(tail);
    let (target, tail) = if !bare.is_empty() {
        (MarkdownTarget { text: bare, nested: false }, tail)
    } else if padded.starts_with('<') {
        angle_destination(padded)?
    } else {
        if padded.len() == tail.len() { return None; }
        let mut depth = 0;
        let end = padded.find(|c: char| match c {
            '(' => { depth += 1; false }
            ')' if depth != 0 => { depth -= 1; false }
            _ => c.is_whitespace() || matches!(c, '<' | '>' | ')'),
        }).unwrap_or(padded.len());
        if depth != 0 { return None; }
        (MarkdownTarget { text: &padded[..end], nested: false }, &padded[end..])
    };
    Some((target, markdown_end(tail)?))
}

fn markdown_end(tail: &str) -> Option<&str> {
    let padded = horizontal(tail);
    if let Some(rest) = padded.strip_prefix(')') { return Some(rest); }
    if padded.len() == tail.len() { return None; }
    let open = *padded.as_bytes().first()?;
    let close = match open { b'\'' | b'"' => open, b'(' => b')', _ => return None };
    let (i, b) = markdown_delimiters(&padded[1..]).find(|&(_, b)| b == open || b == close || matches!(b, b'\r' | b'\n'))?;
    if b != close { return None; }
    horizontal(&padded[i + 2..]).strip_prefix(')')
}

impl<'a> MarkdownTarget<'a> {
    fn scan(self, links: &mut Vec<&'a str>) -> CodeScan<'a> {
        // Probing a whole nested range at each level would rescan its children.
        if self.nested { return CodeScan { rest: self.text, ..CodeScan::default() }; }
        let text = self.text.trim_end_matches(DIAGNOSTIC);
        if file_line(text).is_some() {
            links.push(text);
            return CodeScan::default();
        }
        if web(text) { return CodeScan::default(); }
        if let Some(quote @ ('"' | '\'' | '`')) = text.chars().next()
            && let Some(body) = text[1..].strip_suffix(quote)
        {
            if web(body) { return CodeScan::default(); }
            if body.contains([',', ';']) {
                // Keep a quoted filename intact unless its body yields a list of links.
                return CodeScan { rest: body, quote_retry: Some((text, links.len())), ..CodeScan::default() };
            }
        }
        CodeScan { rest: text, ..CodeScan::default() }
    }
}

fn markdown_links<'a>(
    target: MarkdownTarget<'a>, mut angle_destination: impl FnMut(&'a str) -> Option<(MarkdownTarget<'a>, &'a str)>,
    links: &mut Vec<&'a str>,
) {
    let mut parents = Vec::new();
    let mut scan = target.scan(links);
    loop {
        if !scan.rest.is_empty() {
            let (single, target) = scan.step(&mut angle_destination, links);
            links.extend(single);
            if let Some(target) = target {
                let child = target.scan(links);
                if !child.rest.is_empty() {
                    if !scan.rest.is_empty() || scan.quote_retry.is_some() { parents.push(scan); }
                    scan = child;
                }
            }
        } else if let Some((text, start)) = scan.quote_retry.take() && links.len() - start <= 1 {
            links.truncate(start);
            scan = CodeScan { rest: text, ..CodeScan::default() };
        } else if let Some(parent) = parents.pop() {
            scan = parent;
        } else {
            break;
        }
    }
}

// Split lists outside paired quotes and brackets. Unwrap whole values and call
// arguments before trying the bare item. Quotes offer only their body.
fn code_list<'a>(
    word: &'a str, tail: &mut &'a str, label_depth: &mut usize, java_frame: bool,
    mut angle_destination: impl FnMut(&'a str) -> Option<(MarkdownTarget<'a>, &'a str)>, links: &mut Vec<&'a str>,
) -> Option<MarkdownTarget<'a>> {
    let bytes = word.as_bytes();
    // Ignore tokens too large for the compact offset table (or its allocation layout).
    if bytes.len() > (u32::MAX as usize).min(isize::MAX as usize / size_of::<u32>()) {
        return None;
    }
    let (mut mates, continued_markdown, top) = code_mates(bytes, label_depth);
    let mut path = CodePath::default();
    let mut probe = CodePath::default();
    let (mut i, mut start, mut end, mut quoted) = (0, 0, bytes.len(), false);
    loop {
        let markdown = i < end && bytes[i] == b'(' && (continued_markdown == Some(i)
            || (i > 0 && bytes[i - 1] == b']' && mates[i - 1] as usize == start + 1));
        if markdown && top as usize == i + 1 {
            let bare = &word[i + 1..];
            if !tail.is_empty() && let Some((target, rest)) = markdown_extra(bare, tail, &mut angle_destination) {
                *tail = rest;
                return Some(target);
            }
            // Don't make the label and unclosed opener part of a bare target.
            i += 1;
            start = i;
            continue;
        }
        if i == end || separator(bytes[i]) {
            if !quoted && start < i {
                links.extend(path.link(word, start, i, &mates));
            }
            if i == end {
                if i == bytes.len() { break; }
                end = mates[(mates[i] - 1) as usize] as usize;
                let after = postfix_end(bytes, i + 1);
                if after > i + 1
                    && let Some(at) = (mates[after - 1] as usize).checked_sub(1)
                    && links.last().is_none_or(|link| link.as_ptr() < bytes[at..].as_ptr())
                {
                    links.extend(path.link(word, at, after, &mates));
                }
                i = after;
            } else {
                i += 1;
            }
            start = i;
            quoted = false;
        } else if mates[i] as usize > i {
            let close = mates[i] as usize;
            let b = bytes[i];
            if matches!(b, b'\'' | b'"' | b'`') {
                links.extend(path.quoted(word, i + 1, close, &mut mates));
                quoted = true;
            } else if markdown || value_start(&bytes[..i]) || assignment_value(&bytes[..i])
                || (b == b'(' && identifier_value(&bytes[..i], true, java_frame))
            {
                let after = postfix_end(bytes, close + 1);
                if after == end || (after < end && separator(bytes[after])) {
                    if markdown && let Some(link) = probe.markdown(word, i + 1, close, &mates) {
                        links.push(link);
                        (i, start) = (after, after);
                    } else {
                        // Save the return frame and optional bare fallback start in the mate table.
                        mates[i] = end as u32;
                        if !quoted && after > close + 1 { mates[after - 1] = start as u32 + 1; }
                        end = close;
                        i += 1;
                        (start, quoted) = (i, false);
                    }
                    continue;
                }
            }
            i = close + 1;
        } else {
            i += 1;
        }
    }
    None
}

fn code_number(text: &str, delimiter: char) -> Option<(&str, &str)> {
    let suffix = text.trim_end_matches(|c: char| c.is_ascii_digit());
    if suffix.len() == text.len() { return None; }
    let prefix = suffix.strip_suffix('+').unwrap_or(suffix);
    Some((prefix.strip_suffix(delimiter)?, &text[prefix.len()..]))
}

fn code_location(target: &str) -> Option<(&str, usize)> {
    let (path, line) = if let Some((path, last)) = code_number(target, ':') {
        // Don't mistake a multi-line range end for a column on a different file.
        if code_number(path, '-').is_some_and(|(head, _)| code_number(head, ':').is_some()) {
            return None;
        }
        last.parse::<usize>().ok()?;
        code_number(path, ':').unwrap_or((path, last))
    } else {
        let (head, last) = code_number(target, '-')?;
        let (path, first) = code_number(head, ':')?;
        if first.parse::<usize>().ok()? > last.parse::<usize>().ok()? { return None; }
        code_number(path, ':').unwrap_or((path, first))
    };
    if path.ends_with(':') || code_number(path, ':').is_some() { return None; }
    Some((path, line.parse().ok()?))
}

// Candidate path ends advance, even for nested fallbacks: a fallback's path
// ends at its closing bracket. Scan path bytes once instead of rescanning groups.
#[derive(Default)]
struct CodePath {
    scanned: usize,
    marker: usize,
    invalid: usize,
}

impl CodePath {
    fn quoted<'a>(&mut self, word: &'a str, mut start: usize, mut end: usize, mates: &mut [u32]) -> Option<&'a str> {
        let bytes = word.as_bytes();
        end = start + word[start..end].trim_end_matches(DIAGNOSTIC).len();
        if start < end && bracket_pair(bytes[start], bytes[end - 1]) {
            let mut top = 0;
            for i in start..end {
                pair_bracket(bytes, mates, i, &mut top);
            }
            while start < end && mates[start] as usize == end - 1 && bracket_pair(bytes[start], bytes[end - 1]) {
                start += 1;
                end -= 1;
            }
        }
        self.link(word, start, end, mates)
    }

    fn link<'a>(&mut self, word: &'a str, start: usize, end: usize, mates: &[u32]) -> Option<&'a str> {
        let (target, path) = code_target(word, start, end, mates)?;
        let bytes = word.as_bytes();
        let path_end = start + path.len();
        debug_assert!(self.scanned <= path_end);
        for i in self.scanned..path_end {
            match bytes[i] {
                b'/' | b'\\' | b'.' => self.marker = i + 1,
                b'\0' | b'\r' | b'\n' => self.invalid = i + 1,
                b':' if i > 0 && bytes[i - 1] == b':' => self.invalid = i,
                _ => {}
            }
        }
        self.scanned = path_end;
        (self.invalid <= start && (self.marker > start || bytes[start].is_ascii_uppercase()))
            .then_some(target)
    }

    // A failed direct match can uncover earlier candidates inside its destination.
    // These probes have increasing starts, not necessarily increasing ends.
    fn markdown<'a>(&mut self, word: &'a str, start: usize, end: usize, mates: &[u32]) -> Option<&'a str> {
        let (target, path) = code_target(word, start, end, mates)?;
        let bytes = word.as_bytes();
        let end = start + path.len();
        let marker = bytes[start].is_ascii_uppercase() || within(&mut self.marker, start, end, |i| matches!(bytes[i], b'/' | b'\\' | b'.'));
        (marker && !within(&mut self.invalid, start, end, |i| matches!(bytes[i], b'\0' | b'\r' | b'\n')
            || (i > start && bytes[i - 1..=i] == *b"::"))).then_some(target)
    }
}

fn within(at: &mut usize, start: usize, end: usize, hit: impl Fn(usize) -> bool) -> bool {
    *at = (*at).max(start);
    while *at < end && !hit(*at) { *at += 1; }
    *at < end
}

fn code_target<'a>(word: &'a str, start: usize, mut end: usize, mates: &[u32]) -> Option<(&'a str, &'a str)> {
    while end > start {
        let i = end - 1;
        match word.as_bytes()[i] {
            b'.' | b',' | b';' | b'!' | b'*' | b'~' | b':' => end = i,
            b')' | b']' | b'}' if mates.get(i).is_none_or(|&mate| mate == 0) => end = i,
            _ => break,
        }
    }
    let target = &word[start..end];
    let (path, line) = code_location(target)?;
    // Words contain no whitespace, so URL rejection only needs the scheme and a nonempty host.
    (line > 0 && !path.is_empty() && !["http://", "https://"].iter().any(|scheme|
        path.strip_prefix(scheme).is_some_and(|host| !host.is_empty()))).then_some((target, path))
}

pub(super) fn link_at(text: &str, byte: usize) -> Option<&str> {
    links(text, false).find(|target| {
        let start = target.as_ptr() as usize - text.as_ptr() as usize;
        (start..start + target.len()).contains(&byte)
    })
}

// Board hosts use Unix paths, even when the viewer runs on Windows.

pub(super) fn resolved<'a>(path: &'a str, root: &str) -> Cow<'a, str> {
    if path.starts_with('/') || root.is_empty() {
        path.into()
    } else {
        format!("{}/{path}", root.trim_end_matches('/')).into()
    }
}

pub(super) fn normalized(path: &str) -> (bool, Vec<&str>) {
    let absolute = path.starts_with('/');
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            ".." if absolute => {}
            part => parts.push(part),
        }
    }
    (absolute, parts)
}

/// The file on disk that a code tile shows, or None if it shows another version of it.
pub(super) fn live_code_path(object: &BoardObject, board_root: &str) -> Option<String> {
    if object.kind != Kind::Code || !object.live_code_source || object.archived() {
        return None;
    }
    // The host refuses these saved spellings before it cleans the path.
    let saved_path = object.own_title()?;
    if saved_path.starts_with('~') || saved_path.contains(['\0', '\r', '\n']) {
        return None;
    }
    let root = object.file_root.as_deref().filter(|root| !root.is_empty())
        .map_or(Cow::Borrowed(board_root), |root| resolved(root, board_root));
    Some(resolved(saved_path, &root).into_owned())
}

/// The first tile that shows the file `path`, or `first` if it does.
pub(super) fn existing_code(scene: &easl_desktop::Scene, path: &str, first: Option<&str>) -> Option<(String, Frame)> {
    let mut wanted = None;
    first.and_then(|id| scene.object(id)).into_iter().chain(scene.on_board()).find_map(|object| {
        let file = live_code_path(object, &scene.root)?;
        if file != path && normalized(&file) != *wanted.get_or_insert_with(|| normalized(path)) {
            return None;
        }
        Some((object.id.clone(), object.drawable_frame()?))
    })
}

enum Origin<'a> {
    Directory(Option<&'a str>),
    Note(&'a str),
    /// A question on the board: a new tile goes beside it, as it is still to be answered.
    Question(&'a str),
}

fn note_destination<'a>(
    note: Option<&'a BoardObject>,
    path: &'a str,
    board_root: &str,
) -> (Cow<'a, str>, Option<&'a CodeRef>) {
    if let Some(reference) = note.and_then(|note| note.note_ref.as_ref()) {
        return (path.into(), Some(reference));
    }
    let root = note.and_then(|note| note.file_root.as_deref()).filter(|root| !root.is_empty());
    let root = root.map_or(Cow::Borrowed(board_root), |root| resolved(root, board_root));
    (resolved(path, &root), None)
}

impl Viewer {
    pub(super) fn content_hit(&self, id: &str, at: Point<Pixels>, window: &Window) -> bool {
        let at = xy(at);
        self.camera.zoom() >= BODY_ZOOM
            && self.tool == Tool::Select
            && !self.space_down
            && self.drag.is_none()
            && self.viewport(window).contains(at)
            && !self.dialogs().into_iter().any(|open| open)
            && self
                .scene
                .as_ref()
                .and_then(|scene| {
                    Self::object_at(
                        scene,
                        self.camera,
                        CanvasHit::Select {
                            shapes: self.edit_scene().is_some(),
                        },
                        self.edits.preview(),
                        at,
                        self.active_group(scene).map(BoardObject::members),
                    )
                })
                .is_some_and(|object| object.id == id)
    }

    pub(super) fn open_content_link(
        &mut self,
        target: &str,
        root: Option<&str>,
        elsewhere: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.follow_content_link(target, Origin::Directory(root), elsewhere, window, cx);
    }

    pub(super) fn open_note_content_link(
        &mut self,
        source: &str,
        target: &str,
        elsewhere: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.follow_content_link(target, Origin::Note(source), elsewhere, window, cx);
    }

    /// Follows the web link `url` in the tile `source`: beside it, or in the user's own browser.
    pub(super) fn open_link(&mut self, url: &str, source: &str, elsewhere: bool, window: &mut Window, cx: &mut Context<Self>) {
        if elsewhere {
            cx.open_url(url);
        } else {
            self.open_web_page(url, None, Some(source), window, cx);
        }
    }

    /// `elsewhere`: a web page in the user's own browser, and the text of a page's file.
    fn follow_content_link(
        &mut self,
        target: &str,
        origin: Origin<'_>,
        elsewhere: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // What looks like a file in a note was told from other text when the note was laid out.
        let place = if matches!(origin, Origin::Note(_)) { explicit_file_line } else { file_line };
        let beside = match origin {
            Origin::Directory(_) => None,
            Origin::Note(id) | Origin::Question(id) => Some(id),
        };
        if web(target) {
            if elsewhere { cx.open_url(target) } else { self.open_web_page(target, None, beside, window, cx) }
        } else if let Some((path, line)) = place(target) {
            self.jump_code(path, line, origin, window, cx);
        } else if media_link(target) && let Some(scene) = self.edit_scene() {
            let (path, reference) = match origin {
                Origin::Directory(root) => {
                    (resolved(target, root.filter(|root| !root.is_empty()).unwrap_or(&scene.root)), None)
                }
                Origin::Note(id) => note_destination(scene.object(id), target, &scene.root),
                Origin::Question(_) => (resolved(target, &scene.root), None),
            };
            // A page as it was at a commit is not in a file.
            if page(target) && (elsewhere || reference.is_some()) {
                return self.jump_code(target, 1, origin, window, cx);
            }
            let path = path.into_owned();
            self.open_media(&path, beside, window, cx);
        }
    }

    pub(super) fn open_code_at(
        &mut self,
        path: &str,
        line: usize,
        root: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump_code(path, line, Origin::Directory(root), window, cx);
    }

    pub(super) fn open_code_beside(
        &mut self, question: &str, path: &str, line: usize, window: &mut Window, cx: &mut Context<Self>,
    ) {
        self.jump_code(path, line, Origin::Question(question), window, cx);
    }

    fn jump_code(
        &mut self,
        path: &str,
        line: usize,
        origin: Origin<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scene) = self.edit_scene() else {
            return;
        };
        let (destination, reference) = match origin {
            Origin::Directory(root) => {
                let root = root.filter(|root| !root.is_empty()).unwrap_or(&scene.root);
                (resolved(path, root), None)
            }
            Origin::Note(id) => note_destination(scene.object(id), path, &scene.root),
            Origin::Question(_) => (resolved(path, &scene.root), None),
        };
        let existing = if reference.is_none() {
            existing_code(scene, &destination, None)
        } else {
            None
        };
        let epoch = scene.epoch;
        if let Some((id, frame)) = existing {
            self.release_composer();
            self.show_link_target(&id, frame, window);
            self.acknowledge_selection(false, cx);
            self.code.jump(&id, line);
            self.keyboard.focus(window, cx);
        } else if !self.edits.busy() {
            let path = destination.into_owned();
            let reference = reference.cloned();
            let from = match origin {
                Origin::Note(id) | Origin::Question(id) => scene.object(id),
                Origin::Directory(_) => None,
            };
            let frame = match from {
                Some(tile) => self.frame_beside(tile.frame, CODE, window),
                None => self.new_tile_frame(CODE, window),
            };
            self.leave_tile(window, cx);
            let edit = self
                .edits
                .author(epoch, EditAction::CreateCode { frame, path, range: Some(line..=line), reference, require_location: false });
            self.send_edit(edit);
        }
        cx.notify();
    }
}

#[cfg(test)]
type CodeLink = (&'static str, &'static str, usize);

#[cfg(test)]
pub(super) const CODE_LINK_CASES: &[(&str, &[CodeLink])] = {
    const A: CodeLink = ("a.rs:1", "a.rs", 1);
    const B: CodeLink = ("b.rs:2", "b.rs", 2);
    const PAIR: &[CodeLink] = &[A, B];
    const LIB: &[CodeLink] = &[("src/lib.rs:7", "src/lib.rs", 7)];
    const ONEIL: &[CodeLink] = &[("src/O'Neil.rs:7", "src/O'Neil.rs", 7)];
    const MAIN: CodeLink = ("src/main.rs:7", "src/main.rs", 7);
    const REPORT: CodeLink = ("src/report,2024.rs:7", "src/report,2024.rs", 7);
    const RANGE: CodeLink = ("src/Lib.hs:8:3-5", "src/Lib.hs", 8);
    &[
        ("src/foo(bar).rs:7", &[("src/foo(bar).rs:7", "src/foo(bar).rs", 7)]),
        ("foo(src/bar.rs:7)", &[("src/bar.rs:7", "src/bar.rs", 7)]),
        ("[label](src/fenced.rs:42)", &[("src/fenced.rs:42", "src/fenced.rs", 42)]),
        ("[open file](src/main.rs:7) [é [file] name](src/main.rs:7)", &[MAIN; 2]),
        ("[inspect](src/report,2024.rs:7) [open file](src/report,2024.rs:7) [open file](<src/report,2024.rs:7>)", &[REPORT; 3]),
        (r#"[open](src/main.rs:7 "source") [open file](src/main.rs:7 'title') [open](<src/main.rs:7> "title")"#, &[MAIN; 3]),
        (r#"[open]( src/main.rs:7 (title; a.rs:1)) [open](<src/main.rs:7> 'it\'s a.rs:1') b.rs:2"#, &[MAIN, MAIN, B]),
        ("[open](<src/é report;2024.rs:7>)", &[("src/é report;2024.rs:7", "src/é report;2024.rs", 7)]),
        (r#"[open]((src/main.rs:7)) [open]([src/main.rs:7]) [open]("src/main.rs:7") [open file]({src/main.rs:7})"#, &[MAIN; 4]),
        ("[open]( (src/main.rs:7)) [open]( [src/main.rs:7]) [open]( {src/main.rs:7}) [open]( [src/main.rs:7] )", &[MAIN; 4]),
        (r#"[open]( (src/main.rs:7) 'a.rs:1') [open]([src/main.rs:7] "a.rs:1") [open]( {src/main.rs:7} (a.rs:1))"#, &[MAIN; 3]),
        (r#"[open]( [src/main.rs:7] "a.rs:1") [open]((src/main.rs:7) 'a.rs:1') [open]({src/main.rs:7} (a.rs:1))"#, &[MAIN; 3]),
        (r#"[open]( "src/main.rs:7") [open]( "src/main.rs:7" 'a.rs:1') [open]( 'src/main.rs:7' "a.rs:1")"#, &[MAIN; 3]),
        (r#"[open]( "a.rs:1,b.rs:2") [open]( "a.rs:1,b.rs:2" 'c.rs:3')"#, &[A, B, A, B]),
        (r#"[open]( "src/report,2024.rs:7" 'a.rs:1') [open](  <src/report,2024.rs:7> "a.rs:1")"#, &[REPORT; 2]),
        ("[open]( src/main.rs:7 'a.rs:1') [open]( <src/main.rs:7> 'a.rs:1')", &[MAIN; 2]),
        (r#"[open]( <"src/main.rs:7"> 'a.rs:1') [open]( <(src/main.rs:7)> 'a.rs:1')"#, &[MAIN; 2]),
        ("[x](<[y](a.rs:1 'b.rs:2')>)", &[A]),
        ("[x](<at java.base/pkg.Cls.run(a.rs:1)>)", &[A]),
        ("[x](<[y](<[z](a.rs:1 'b.rs:2')> 'c.rs:3')>)", &[A]),
        ("[x](<[y](a.rs:1 'b.rs:2')> 'c.rs:3') d.rs:4", &[A, ("d.rs:4", "d.rs", 4)]),
        (r#"[x](<a.rs:1 at java.base/pkg.Cls.run(b.rs:2) [y](c.rs:3 "d.rs:4")>)"#, &[A, B, ("c.rs:3", "c.rs", 3)]),
        (r"[x](<[\<](a.rs:1)>)", &[A]),
        (r"[x](<[\>](a.rs:1 'b.rs:2')>)", &[A]),
        (r"[x](<[\\<](a.rs:1)>)", &[]),
        (r"[x](<[\\\<](a.rs:1)>)", &[A]),
        (r"[\<](a.rs:1) [\>](a.rs:1)", &[A; 2]),
        ("[x](<[<](a.rs:1)>)", &[]),
        ("[x](<[>](a.rs:1)>)", &[]),
        ("[open<file](a.rs:1) [open>file](a.rs:1)", &[]),
        ("[x](<[y](a.rs:1 'b.rs:2 >)')>)", &[A]),
        (r#"[x](<[y](a.rs:1 "b.rs:2 >)")>)"#, &[A]),
        ("[x](<[y](a.rs:1 'b.rs:2 <)')>)", &[A]),
        ("[x](<[y](a.rs:1 (b.rs:2 >))>)", &[A]),
        (r"[x](<[y](a.rs:1 'b.rs:2 \'>)')>)", &[A]),
        ("[x](<[y](a.rs:1 '<') b.rs:2>)", PAIR),
        ("[x](<[y](a.rs:1 '>') b.rs:2>)", PAIR),
        (r#"[x](<[y](a.rs:1 "<") b.rs:2>)"#, PAIR),
        (r#"[x](<[y](a.rs:1 ">") b.rs:2>)"#, PAIR),
        ("[x](<[y](a.rs:1 (<)) b.rs:2>)", PAIR),
        ("[x](<[y](a.rs:1 (>)) b.rs:2>)", PAIR),
        ("[x](<[a](b 'c') d.rs:1>)", &[("[a](b 'c') d.rs:1", "[a](b 'c') d.rs", 1)]),
        ("[x](<[RFC](draft 'v2') notes.md:1>)", &[("[RFC](draft 'v2') notes.md:1", "[RFC](draft 'v2') notes.md", 1)]),
        ("[x](<[a](b 'c <') d.rs:1>)", &[("[a](b 'c <') d.rs:1", "[a](b 'c <') d.rs", 1)]),
        ("[x](<[a](b 'c >') d.rs:1>)", &[("[a](b 'c >') d.rs:1", "[a](b 'c >') d.rs", 1)]),
        ("[x](<[y]((a.rs:1) '<') b.rs:2>)", PAIR),
        ("[x](<[y [nested](label.rs:3)](a.rs:1 '>') b.rs:2>)", PAIR),
        ("[x](<[a [nested](label.rs:3)](b 'c >') d.rs:1>)", &[
            ("[a [nested](label.rs:3)](b 'c >') d.rs:1", "[a [nested](label.rs:3)](b 'c >') d.rs", 1),
        ]),
        ("[x](<[y](<[z](a.rs:1 'b.rs:2 >)')> 'c.rs:3 >)')>)", &[A]),
        ("[x](<[long label]( a.rs:1 'b.rs:2 >)')> 'c.rs:3') d.rs:4", &[A, ("d.rs:4", "d.rs", 4)]),
        ("[x](<src/don't.rs:1>)", &[("src/don't.rs:1", "src/don't.rs", 1)]),
        ("[x](<src/a'b.rs:1> 'c.rs:2')", &[("src/a'b.rs:1", "src/a'b.rs", 1)]),
        ("[x](<src/[draft](O'Neil) notes.rs:1>)", &[("src/[draft](O'Neil) notes.rs:1", "src/[draft](O'Neil) notes.rs", 1)]),
        (r#"[x](<"src/main.rs:7" 'a.rs:1'>)"#, &[MAIN, A]),
        (r#"[x](<src/a"b.rs:1>)"#, &[(r#"src/a"b.rs:1"#, r#"src/a"b.rs"#, 1)]),
        ("[x](<[y](a.rs:1 'unclosed >)", &[A]),
        (r#"[open]( <https://example.org> 'a.rs:1') [open]( https://example.org "a.rs:1") [open]( not-a-file 'a.rs:1')"#, &[]),
        (r#"[open]( <https://example.org/foo:1> 'a.rs:1') [open]( https://example.org/foo:1 "a.rs:1") [open]( <https://example.org/foo:1,a.rs:2> 'b.rs:2')"#, &[]),
        ("[open]( [src/main.rs:7] 'c.rs:3'),b.rs:2", &[MAIN, B]),
        ("[open]( (src/main.rs:7) unclosed", &[MAIN]),
        (r#"[open]( "src/main.rs:7" unclosed"#, &[MAIN]),
        ("[a]( [a]( [a]( [a]( [a]( src/main.rs:7)))))", &[MAIN]),
        ("[a]( [a]( [a]( [a]( [a]( src/main.rs:7", &[MAIN]),
        ("[a]( (a)(b)(c)(d)(e) ) [a]( [b](src/main.rs:7))", &[MAIN]),
        (r#"[open]( "x" 'y') [open]( (x)) [open]( <https://example.org> 'y') [open]( [x] "y")"#, &[]),
        ("[open]([x](call(Makefile:1):2):3)", &[("Makefile:1", "Makefile", 1)]),
        ("[inspect](src/report(a);2024.rs:7) [open\tfile](src/report(a);2024.rs:7);b.rs:2", &[
            ("src/report(a);2024.rs:7", "src/report(a);2024.rs", 7), ("src/report(a);2024.rs:7", "src/report(a);2024.rs", 7), B,
        ]),
        ("file](src/main.rs:7) indexed[open file](src/main.rs:7) [closed] file](src/main.rs:7)", &[]),
        ("at com.example.App.main(App.java:42)", &[("App.java:42", "App.java", 42)]),
        ("pkg::mod::fn(src/lib.rs:10),::ns::Worker::run(job.cc:9)", &[("src/lib.rs:10", "src/lib.rs", 10), ("job.cc:9", "job.cc", 9)]),
        ("pkg.$Worker.run(main.js:2:4);pkg.worker.run(task.py:4)", &[("main.js:2:4", "main.js", 2), ("task.py:4", "task.py", 4)]),
        ("at java.base/java.lang.Thread.run(Thread.java:840) at app//com.example.App.main(App.java:42) at my.mod@1.0/pkg.Cls.fn(Cls.java:9)", &[
            ("Thread.java:840", "Thread.java", 840), ("App.java:42", "App.java", 42), ("Cls.java:9", "Cls.java", 9),
        ]),
        ("at loader/my.mod@1.0-beta/pkg.Cls$Inner.fn(Cls.java:9) dir/app.run(a.rs:1) at dir/run(b.rs:2) app..run(b.rs:2)", &[("Cls.java:9", "Cls.java", 9)]),
        (r#""(src/main.rs:7)" '[src/main.rs:7]' "(src/main.rs:7:3)" "(src/main.rs:7):" '[src/main.rs:7]:' "(src/main.rs:7:3):" "(src/Lib.hs:8:3-5):.!~""#, &[
            MAIN, MAIN, ("src/main.rs:7:3", "src/main.rs", 7), MAIN, MAIN, ("src/main.rs:7:3", "src/main.rs", 7), RANGE,
        ]),
        ("`({a.rs:1})`", &[A]),
        (r#""(demo).rs:7" "a.rs:1,b.rs:2""#, &[("(demo).rs:7", "(demo).rs", 7), ("a.rs:1,b.rs:2", "a.rs:1,b.rs", 2)]),
        ("src/main.rs:7: src/main.rs:7:3:,src/main.rs:7-9:", &[
            ("src/main.rs:7", "src/main.rs", 7), ("src/main.rs:7:3", "src/main.rs", 7), ("src/main.rs:7-9", "src/main.rs", 7),
        ]),
        ("read(a.rs:1-2:): b.rs:2-2 a.rs:2-1: a.rs:0-2: a.rs:1-:", &[("a.rs:1-2", "a.rs", 1), ("b.rs:2-2", "b.rs", 2)]),
        ("src/Lib.hs:8:3-5: src/Lib.hs:8:3-5 src/Lib.hs:0:3-5 src/Lib.hs:8:5-3 src/Lib.hs:8:3-9:5 src/Lib.hs:8::3-5 src/Lib.hs::8:3-5", &[RANGE; 2]),
        ("call([src/foo[bar]{baz}=v.rs:8:2])", &[("src/foo[bar]{baz}=v.rs:8:2", "src/foo[bar]{baz}=v.rs", 8)]),
        ("(test).rs:9", &[("(test).rs:9", "(test).rs", 9)]),
        ("call(Makefile:1)", &[("Makefile:1", "Makefile", 1)]),
        ("src/routes/[id]/page.tsx:12", &[("src/routes/[id]/page.tsx:12", "src/routes/[id]/page.tsx", 12)]),
        ("app/(auth)/login.tsx:8", &[("app/(auth)/login.tsx:8", "app/(auth)/login.tsx", 8)]),
        ("src/O'Neil.rs:7", ONEIL),
        ("call('src/O'Neil.rs:7')", ONEIL),
        (r#""src/O"Neil.rs:8""#, &[(r#"src/O"Neil.rs:8"#, r#"src/O"Neil.rs"#, 8)]),
        ("`src/O`Neil.rs:9`", &[("src/O`Neil.rs:9", "src/O`Neil.rs", 9)]),
        ("'src/O''Neil.rs:7'", &[("src/O''Neil.rs:7", "src/O''Neil.rs", 7)]),
        (r#"src/foo("bar").rs:7"#, &[(r#"src/foo("bar").rs:7"#, r#"src/foo("bar").rs"#, 7)]),
        ("src/schema['old','new'].rs:7", &[("src/schema['old','new'].rs:7", "src/schema['old','new'].rs", 7)]),
        ("call(src/schema['old.rs:1','new'].rs:7)", &[("src/schema['old.rs:1','new'].rs:7", "src/schema['old.rs:1','new'].rs", 7)]),
        ("src/schema['old.rs:1']:42", &[("src/schema['old.rs:1']:42", "src/schema['old.rs:1']", 42)]),
        ("src/schema='old.rs:1':42", &[("src/schema='old.rs:1':42", "src/schema='old.rs:1'", 42)]),
        ("path='src/bar.rs:7'", &[("src/bar.rs:7", "src/bar.rs", 7)]),
        (r#"path="src/lib.rs:7":42"#, LIB),
        (r#""src/lib.rs:7":42"#, LIB),
        (r#"call("src/lib.rs:7":42)"#, LIB),
        (r#"call("src/lib.rs:7":+42):+9"#, LIB),
        ("call('label', 'src/a.rs:1')", &[("src/a.rs:1", "src/a.rs", 1)]),
        ("call('src/b.rs:2','src/c.rs:3')", &[("src/b.rs:2", "src/b.rs", 2), ("src/c.rs:3", "src/c.rs", 3)]),
        ("f(a.rs:1,2)", &[A]),
        ("[a.rs:1,2]:42", &[A]),
        ("f(2;a.rs:1)", &[A]),
        (r#"[a.rs:1,"n:1",b.rs:2]"#, PAIR),
        ("x=[a.rs:1]", &[A]),
        (r#"x=["a.rs:1","b.rs:2"]"#, PAIR),
        (r#"x={a.rs:1};"b.rs:2""#, PAIR),
        ("x=[a.rs:1].rs:42", &[("x=[a.rs:1].rs:42", "x=[a.rs:1].rs", 42)]),
        (r#"_x1=(a.rs:1);f(x={b.rs:2}):+9"#, PAIR),
        ("[label.rs]:42", &[("[label.rs]:42", "[label.rs]", 42)]),
        (r#"["src/lib].rs:7"]:42"#, &[("src/lib].rs:7", "src/lib].rs", 7)]),
        ("<'a.rs:1'> <b.rs:2>.", PAIR),
        ("a.rs:1!,b.rs:2~", PAIR),
        ("src/café/設定.rs:9", &[("src/café/設定.rs:9", "src/café/設定.rs", 9)]),
        (r#"é="a.rs:1":42"#, &[(r#"é="a.rs:1":42"#, r#"é="a.rs:1""#, 42)]),
        ("crate::foo::bar:1 bad.rs:0 localhost:3000 12:30 https://example.com:443", &[]),
    ]
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_exclude_wrappers_and_keep_url_parentheses_and_column() {
        let text = "(src/tile.rs:32:9) [https://example.org/Foo_(bar)]. `bad.rs:0`";
        assert_eq!(links(text, false).collect::<Vec<_>>(), ["src/tile.rs:32:9", "https://example.org/Foo_(bar)"]);
        assert_eq!(file_line(link_at(text, 6).unwrap()), Some(("src/tile.rs", 32)));
        assert_eq!(link_at(text, 0), None);
    }

    #[test]
    fn code_links_follow_value_boundaries() {
        for &(text, expected) in CODE_LINK_CASES {
            let actual: Vec<_> = links(text, true).map(|label| {
                let (path, line) = file_line(label).unwrap();
                (label, path, line)
            }).collect();
            assert_eq!(actual, expected, "{text}");
        }
    }

    #[test]
    fn code_links_keep_unpaired_syntax_literal() {
        let text = "src/[id.rs:1 'src/é.rs:2,b.rs:3 [(c.rs:4] [(d.rs:5) e.rs:6)";
        assert_eq!(
            links(text, true).collect::<Vec<_>>(),
            ["src/[id.rs:1", "'src/é.rs:2", "b.rs:3", "[(c.rs:4", "d.rs:5", "e.rs:6"]
        );
    }

    #[test]
    fn code_link_labels_do_not_cross_line_or_angle_boundaries() {
        let text = "[open\nfile](a.rs:1) [open>file](a.rs:1) [open<file](a.rs:1)";
        assert_eq!(links(text, true).next(), None);
        let text = "[open](a.rs:1 \"title\nb.rs:2 end\") [open](<a.rs:1\r\nb.rs:2>) at\njava.base/pkg.Class.run(a.rs:1)";
        assert_eq!(links(text, true).collect::<Vec<_>>(), ["a.rs:1", "b.rs:2", "a.rs:1", "b.rs:2"]);
    }

    #[test]
    fn code_links_check_line_numbers_without_limiting_wrapper_postfixes() {
        let max = format!("a.rs:{}", usize::MAX);
        let overflow = format!("{max}0");
        let text = format!(r#"{max} {overflow} a.rs:1-{}0: a.rs:1:2-{}0 a.rs:{}0:2-3 bad.rs:0 bad.rs:0:1 bad.rs::1 b.rs:+1 c.rs:1:0 ["d.rs:2"]:{}0"#, usize::MAX, usize::MAX, usize::MAX, usize::MAX);
        let actual: Vec<_> = links(&text, true).map(|target| file_line(target).unwrap()).collect();
        assert_eq!(actual, [("a.rs", usize::MAX), ("b.rs", 1), ("c.rs", 1), ("d.rs", 2)]);
    }

    #[test]
    fn plain_column_ranges_keep_the_line_out_of_the_path() {
        let text = "src/Lib.hs:8:3-5: src/Lib.hs:8:3-5 a.rs:8:3-3 a.rs:0:3-5 a.rs:8:5-3 a.rs:8:3-9:5 a.rs:8::3-5 a.rs::8:3-5";
        let actual: Vec<_> = links(text, false).map(|target| file_line(target).unwrap()).collect();
        assert_eq!(actual, [("src/Lib.hs", 8), ("src/Lib.hs", 8), ("a.rs", 8)]);
    }

    #[test]
    fn code_links_handle_deep_groups_and_long_lists() {
        let nested = format!("{}\"src/lib.rs:7\"{}:42", "[".repeat(65_536), "]".repeat(65_536));
        assert_eq!(links(&nested, true).collect::<Vec<_>>(), ["src/lib.rs:7"]);

        let empty = format!("{}label{}", "[".repeat(65_536), "]:42".repeat(65_536));
        assert_eq!(links(&empty, true).next(), None);

        let list = format!("[{}'a.rs:1']:42", "'a.rs:1',".repeat(4095));
        let links: Vec<_> = links(&list, true).collect();
        assert_eq!(links, vec!["a.rs:1"; 4096]);
    }

    #[test]
    fn code_links_keep_deep_markdown_titles_out_on_a_small_stack() {
        std::thread::Builder::new().stack_size(64 * 1024).spawn(|| {
            let text = format!("{}[y](a.rs:1 'b.rs:2'){} d.rs:4",
                "[x](<".repeat(20_000), "> 'c.rs:3')".repeat(20_000));
            assert_eq!(links(&text, true).collect::<Vec<_>>(), ["a.rs:1", "d.rs:4"]);
        }).unwrap().join().unwrap();
    }

    #[test]
    fn hit_tests_a_24000_cell_token_in_under_four_ms() {
        const LINK: &str = "https://example.org/Foo_(bar)";
        let text = format!("{LINK}{}", ")".repeat(24_000 - LINK.len()));
        let fastest = (0..5)
            .map(|_| {
                let start = std::time::Instant::now();
                let hit = link_at(std::hint::black_box(&text), 8);
                let elapsed = start.elapsed();
                assert_eq!(hit, Some(LINK));
                elapsed
            })
            .min()
            .unwrap();
        assert!(fastest < std::time::Duration::from_millis(4), "{fastest:?}");
    }

    #[test]
    fn note_paths_follow_the_note_worktree_or_ref() {
        let note = |props| -> BoardObject {
            serde_json::from_str(&serde_json::json!({
                "id": "obj_note", "type": "note", "rev": 1, "z": 0,
                "frame": {"x": 0, "y": 0, "w": 300, "h": 200},
                "props": props,
            }).to_string()).unwrap()
        };
        let rooted = note(serde_json::json!({"markdown": "src/lib.rs:3", "root": "../review"}));
        let (path, reference) = note_destination(Some(&rooted), "src/lib.rs", "/repo/board");
        assert_eq!(normalized(&path), normalized("/repo/review/src/lib.rs"));
        assert!(reference.is_none());

        let pinned = note(serde_json::json!({
            "markdown": "src/lib.rs:3", "root": "../review", "ref": "feature", "refSha": "abc123",
        }));
        let (path, reference) = note_destination(Some(&pinned), "src/lib.rs", "/repo/board");
        assert_eq!(path, "src/lib.rs");
        assert_eq!(reference, Some(&CodeRef { name: "feature".into(), sha: Some("abc123".into()) }));
    }

    #[test]
    fn board_and_terminal_relative_paths_match_without_opening_a_local_file() {
        assert_eq!(
            normalized(&resolved(".././main.rs", "/repo/src/test")),
            normalized("/repo/src/main.rs")
        );
        assert_eq!(normalized("/../repo/src/main.rs"), normalized("/repo/src/main.rs"));
        assert_ne!(normalized(r"/repo/src\main.rs"), normalized("/repo/src/main.rs"));
        assert_eq!(resolved(r"D:\repo\lib.rs", "/other"), r"/other/D:\repo\lib.rs");
    }

    #[test]
    fn code_reuse_checks_the_saved_spelling_before_normalizing() {
        let scene = |path: &str| {
            let snapshot = serde_json::json!({
                "board": "brd_code", "root": "/repo", "revision": 1,
                "objects": [{
                    "id": "obj_code", "type": "code", "rev": 1, "z": 1,
                    "frame": {"x": 0, "y": 0, "w": 440, "h": 280},
                    "props": {"path": path},
                }],
            });
            easl_desktop::Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
        };
        let wanted = "/repo/justfile";
        for path in ["~/../justfile", "bad\0/../justfile", "bad\r/../justfile", "bad\n/../justfile"] {
            assert_eq!(existing_code(&scene(path), wanted, None), None, "{path:?}");
        }
        let reused = existing_code(&scene("./~/../justfile"), wanted, None).map(|(id, _)| id);
        assert_eq!(reused.as_deref(), Some("obj_code"));
    }
}
