use super::{CanvasHit, Tool, Viewer, center, xy};
use easl_desktop::{BoardObject, CodeRef, EditAction, Frame, Kind};
use gpui::{Context, Pixels, Point, Window};
use std::borrow::Cow;

fn web(target: &str) -> bool {
    target
        .strip_prefix("https://")
        .or_else(|| target.strip_prefix("http://"))
        .is_some_and(|host| !host.is_empty() && !host.contains(char::is_whitespace))
}

pub(super) fn file_line(target: &str) -> Option<(&str, usize)> {
    let (mut path, n) = target.rsplit_once(':')?;
    let mut line = n.parse::<usize>().ok()?;
    if let Some((file, n)) = path.rsplit_once(':')
        && let Ok(n) = n.parse::<usize>()
    {
        path = file;
        line = n;
    }
    (line > 0
        && !web(path)
        && !path.is_empty()
        && !path.contains(['\0', '\n', '\r'])
        && (path.contains(['/', '\\', '.']) || path.starts_with(|c: char| c.is_ascii_uppercase())))
    .then_some((path, line))
}

/// Links in plain terminal or note text. Leave sentence punctuation and enclosing markup out.
pub(super) fn links(text: &str, code: bool) -> impl Iterator<Item = &str> {
    let boundary = |c: char| c.is_whitespace() || matches!(c, '<' | '>');
    let (code_text, plain_text) = if code { (text, "") } else { ("", text) };
    let code = code_text.split(boundary)
        .filter(|word| word.contains(':')).flat_map(code_words);
    let plain = plain_text.split(move |c| boundary(c) || matches!(c, '"' | '\'' | '`'))
        .filter_map(|word| {
            if !word.contains(':') {
                return None;
            }
            let word = word.trim_start_matches(['(', '[', '{', '*', '~']);
            let mut target = word.trim_end_matches(['.', ',', ';', '!', '*', '~']);
            if target.ends_with([')', ']', '}']) {
                let mut excess = [0isize; 3];
                for byte in target.bytes() {
                    match byte {
                        b'(' => excess[0] -= 1,
                        b')' => excess[0] += 1,
                        b'[' => excess[1] -= 1,
                        b']' => excess[1] += 1,
                        b'{' => excess[2] -= 1,
                        b'}' => excess[2] += 1,
                        _ => {}
                    }
                }
                while let Some(index) = match target.as_bytes().last() {
                    Some(b')') => Some(0),
                    Some(b']') => Some(1),
                    Some(b'}') => Some(2),
                    _ => None,
                } {
                    if excess[index] <= 0 {
                        break;
                    }
                    excess[index] -= 1;
                    target = &target[..target.len() - 1];
                }
            }
            target = target.trim_end_matches(['.', ',', ';', '!', ':']);
            (web(target) || file_line(target).is_some()).then_some(target)
        });
    code.chain(plain)
}

fn code_words(word: &str) -> impl Iterator<Item = &str> {
    let simple = !word.contains([',', ';', '"', '\'', '`', '(', '[', '{']);
    let single = simple.then(|| code_link(word)).flatten();
    let word = word.trim_end_matches(['.', ',', ';', '!', '*', '~']);
    let syntax = if simple { Vec::new() } else { CodeList::new(word).parse() };
    single.into_iter().chain(syntax.into_iter().enumerate().filter_map(move |(start, byte)| {
        (byte.link_end != 0).then(|| &word[start..byte.link_end])
    }))
}

fn quote_kind(byte: u8) -> Option<usize> {
    match byte {
        b'\'' => Some(0),
        b'"' => Some(1),
        b'`' => Some(2),
        _ => None,
    }
}

fn separator(byte: u8) -> bool {
    matches!(byte, b',' | b';')
}

fn closer(byte: u8) -> bool {
    matches!(byte, b')' | b']' | b'}')
}

fn bracket_pair(open: u8, close: u8) -> bool {
    matches!((open, close), (b'(', b')') | (b'[', b']') | (b'{', b'}'))
}

fn opens_group(byte: u8) -> bool {
    matches!(byte, b'(' | b'[' | b'{')
}

fn ends_group_value(tail: &str) -> bool {
    let boundary = |at| tail.as_bytes().get(at).is_none_or(|&b| separator(b) || closer(b));
    boundary(0) || code_postfix(tail, 0).is_some_and(boundary)
}

enum QuoteOwner {
    First,
    Sibling,
    FirstThrough(usize),
}

// Find a complete wrapper starting at a separator inside the competing quote.
// This walk stays between adjacent same-kind openers, even in deeply nested tokens.
fn sibling_wrapper(
    word: &str, syntax: &[CodeByte], open: usize, sibling: usize, quote_end: usize, after_quote: usize,
) -> Option<(usize, usize)> {
    let bytes = word.as_bytes();
    let (mut start, mut i) = (open + 1, open + 1);
    let mut wrapper = None;
    let mut limit = bytes.len();
    let mut obstructed = false;
    while i < sibling {
        let byte = bytes[i];
        if separator(byte) {
            start = i + 1;
            obstructed = false;
        } else if opens_group(byte) {
            let end = syntax[i].invalid;
            if end > quote_end && end < limit && start > open + 1 && !obstructed
                && (i == start || byte == b'(' || starts_code_assignment(&word[start..i]))
            {
                wrapper.get_or_insert((start - 1, end));
                start = i + 1;
                limit = end;
            } else if end > i && end < sibling {
                i = end + 1;
                continue;
            } else {
                obstructed = true;
            }
        } else if quote_kind(byte).is_some() && syntax[i].mate > i && syntax[i].mate < sibling {
            i = syntax[i].mate + 1;
            continue;
        }
        i += 1;
    }
    let at_boundary = |at| at == limit || (at < limit && separator(bytes[at]));
    wrapper.filter(|_| {
        !obstructed && (start == sibling || starts_code_assignment(&word[start..sibling]))
            && (at_boundary(quote_end + 1) || at_boundary(after_quote))
    })
}

fn quote_owner(
    word: &str, syntax: &[CodeByte], open: usize, sibling: usize,
    group: usize, lost_enclosure: bool,
    cache: &mut QuoteCache,
) -> QuoteOwner {
    let body = &word[open + 1..sibling];
    let end = syntax[open].mate;
    let group_end = syntax[group].mate;
    let alternate_end = syntax[group].link_end;
    if cache.end != end {
        *cache = QuoteCache {
            end,
            postfix: code_postfix(word, end + 1).unwrap_or(end + 1),
            trailing: end + 1 + word.as_bytes()[end + 1..].iter().take_while(|&&b| closer(b)).count(),
            target: QuoteTarget::new(word, open + 1, end),
        };
    }
    let is_link = |start| cache.target.as_ref().is_some_and(|target| target.accepts(word, start));
    if !lost_enclosure
        && let Some((sep, close)) = sibling_wrapper(word, syntax, open, sibling, end, cache.postfix)
        // A competing opener must not borrow the enclosing group's only closer.
        && (group_end == 0 || alternate_end > close)
        && code_link(&word[open + 1..sep]).is_some()
    {
        if is_link(sibling + 1) {
            return QuoteOwner::Sibling;
        }
        if close < cache.trailing && is_link(open + 1) {
            return QuoteOwner::FirstThrough(close + 1);
        }
    }
    let Some((left, prefix)) = body.rsplit_once([',', ';']) else {
        return QuoteOwner::First;
    };
    if !prefix.is_empty() && !starts_code_assignment(prefix) {
        return QuoteOwner::First;
    }
    let closes_group = group_end == 0
        && left.bytes().rposition(|b| bracket_pair(word.as_bytes()[group], b)).is_some_and(|close| {
            let tail = left[close + 1..].trim_start_matches([')', ']', '}']);
            tail.is_empty() || code_postfix(tail, 0) == Some(tail.len())
        });
    if closes_group || (code_link(left).is_some() && (is_link(sibling + 1) || !is_link(open + 1))) {
        QuoteOwner::Sibling
    } else {
        QuoteOwner::First
    }
}

#[derive(Default)]
struct QuoteCache {
    end: usize,
    postfix: usize,
    trailing: usize,
    target: Option<QuoteTarget>,
}

// All competing openers of one kind that share a close share its numeric suffix.
// Index that suffix once rather than revalidating successively shorter bodies.
enum QuoteTarget {
    Wrapped { last_start: usize },
    Bare { path_end: usize, marker: usize, invalid: usize },
}

impl QuoteTarget {
    fn new(word: &str, start: usize, end: usize) -> Option<Self> {
        let (target, wrapper) = code_target(&word[start..end])?;
        if let Some(wrapper) = wrapper {
            return valid_code_target(target).then_some(Self::Wrapped { last_start: start + wrapper });
        }
        let (path, line) = code_number(target)?;
        let (path, line) = code_number(path).unwrap_or((path, line));
        if line == 0 {
            return None;
        }
        let marker = path.rfind(['/', '\\', '.']).map_or(0, |i| start + i + 1);
        let control = path.rfind(['\0', '\r', '\n']).map_or(0, |i| start + i + 1);
        let double_colon = path.rfind("::").map_or(0, |i| start + i + 1);
        Some(Self::Bare { path_end: start + path.len(), marker, invalid: control.max(double_colon) })
    }

    fn accepts(&self, word: &str, start: usize) -> bool {
        match *self {
            Self::Wrapped { last_start } => start <= last_start,
            Self::Bare { path_end, marker, invalid } => {
                start < path_end && invalid <= start
                    && (marker > start || word.as_bytes()[start].is_ascii_uppercase())
                    // Code words cannot contain whitespace.
                    && !["http://", "https://"].iter().any(|scheme|
                        word[start..path_end].strip_prefix(scheme).is_some_and(|host| !host.is_empty()))
            }
        }
    }
}

fn code_postfix(word: &str, at: usize) -> Option<usize> {
    let suffix = word.get(at..)?.strip_prefix(':')?;
    let digits = suffix.strip_prefix('+').unwrap_or(suffix);
    let digits_end = digits.bytes().take_while(u8::is_ascii_digit).count();
    let end = word.len() - (digits.len() - digits_end);
    word[at + 1..end].parse::<usize>().ok().map(|_| end)
}

fn code_number(text: &str) -> Option<(&str, usize)> {
    let suffix = text.trim_end_matches(|c: char| c.is_ascii_digit());
    let prefix = suffix.strip_suffix('+').unwrap_or(suffix);
    Some((prefix.strip_suffix(':')?, text[prefix.len()..].parse().ok()?))
}

#[derive(Clone, Default)]
struct CodeByte {
    mate: usize,
    marker: usize,
    invalid: usize,
    link_end: usize,
}

struct CodeList<'a> {
    word: &'a str,
    syntax: Vec<CodeByte>,
    trailing_closers: usize,
    links: usize,
}

struct CodeFrame<'a> {
    next: usize,
    end: usize,
    bare: Option<Bare<'a>>,
    list: bool,
}

struct Bare<'a> {
    start: usize,
    target: Option<&'a str>,
    quoted: bool,
}

impl<'a> CodeList<'a> {
    fn new(word: &'a str) -> Self {
        let bytes = word.as_bytes();
        let mut syntax = vec![CodeByte::default(); bytes.len()];
        let mut quotes = [(0, 0); 3];
        let mut competing = false;
        let mut boundary = true;
        // Find quote ends from the right. Several opener-looking bytes can share an end.
        for (i, byte) in bytes.iter().copied().enumerate().rev() {
            if let Some(kind) = quote_kind(byte) {
                let opens = i == 0 || matches!(bytes[i - 1], b'(' | b'[' | b'{' | b'=' | b',' | b';');
                let (close, later) = quotes[kind];
                let ends = if opens && close != 0 && later == 0 {
                    false
                } else {
                    let next = bytes.get(i + 1).copied();
                    let at_separator = next.is_some_and(separator);
                    let strong = (boundary && !at_separator)
                        || (at_separator && (code_number(&word[..i]).is_some()
                            || bytes.get(i + 2).copied().and_then(quote_kind).is_some()))
                        || code_postfix(word, i + 1).is_some_and(|end|
                            bytes.get(end).is_none_or(|&b| separator(b) || closer(b)));
                    strong || ((close == 0 || later != 0) && next.is_some_and(|b| separator(b) || closer(b)))
                };
                if ends {
                    quotes[kind] = (i, 0);
                } else if opens && close != 0 {
                    syntax[i].mate = close;
                    syntax[i].marker = later;
                    competing |= later != 0;
                    quotes[kind].1 = i;
                }
            }
            boundary = separator(byte) || (closer(byte) && boundary);
        }

        let mut brackets = Vec::new();
        if competing {
            // Index brackets under the competing interpretation (the later opener owns the quote).
            let mut quoted_until = 0;
            for (i, byte) in bytes.iter().copied().enumerate() {
                if i < quoted_until {
                    continue;
                }
                if syntax[i].mate != 0 && syntax[i].marker == 0 {
                    quoted_until = syntax[i].mate + 1;
                } else if opens_group(byte) {
                    brackets.push(i);
                } else if let Some(&open) = brackets.last()
                    && bracket_pair(bytes[open], byte)
                {
                    brackets.pop();
                    if ends_group_value(&word[i + 1..]) {
                        syntax[open].invalid = i;
                    }
                }
            }
            brackets.clear();
        }
        let mut targets: [QuoteCache; 3] = Default::default();
        let mut lost_enclosure = None;
        let (mut marker, mut invalid) = (0, 0);
        // Index group ends outside complete quotes before resolving competing openers.
        // `marker` holds the tentative group end or competing quote until the final pass.
        // On the final bracket stack, `mate` and `link_end` hold the two proposed ends.
        for tentative in [true, false] {
            if tentative && !competing {
                continue;
            }
            let mut quoted_until = 0;
            for (i, byte) in bytes.iter().copied().enumerate() {
                if i >= quoted_until {
                    if !opens_group(byte) && syntax[i].mate != 0 {
                        let later = syntax[i].marker;
                        let owner = if !tentative && later != 0 && let Some(&group) = brackets.last() {
                            quote_owner(word, &syntax, i, later, group, lost_enclosure.is_some(),
                                &mut targets[quote_kind(byte).unwrap()])
                        } else {
                            QuoteOwner::First
                        };
                        match owner {
                            QuoteOwner::Sibling => syntax[i].mate = 0,
                            QuoteOwner::First => quoted_until = syntax[i].mate + 1,
                            QuoteOwner::FirstThrough(end) => {
                                // A retained quote can own the competing wrapper's closing punctuation.
                                let after = syntax[i].mate + 1;
                                syntax[after].mate = end;
                                quoted_until = end;
                            }
                        }
                    } else if opens_group(byte) {
                        brackets.push(i);
                        if !tentative && competing {
                            let end = syntax[i].marker;
                            let alternate = syntax[i].invalid;
                            syntax[i].mate = end;
                            syntax[i].link_end = alternate;
                            if alternate < end && lost_enclosure.is_none() {
                                lost_enclosure = Some(i);
                            }
                        }
                    } else if let Some(&open) = brackets.last()
                        && bracket_pair(bytes[open], byte)
                    {
                        brackets.pop();
                        if tentative {
                            if ends_group_value(&word[i + 1..]) {
                                syntax[open].marker = i;
                            }
                        } else {
                            syntax[open].mate = i;
                            syntax[open].link_end = 0;
                            if lost_enclosure == Some(open) {
                                lost_enclosure = None;
                            }
                        }
                    }
                }
                if !tentative {
                    match byte {
                        b'/' | b'\\' | b'.' => marker = i + 1,
                        b'\0' | b'\r' | b'\n' => invalid = i + 1,
                        b':' if i > 0 && bytes[i - 1] == b':' => invalid = i,
                        _ => {}
                    }
                    syntax[i].marker = marker;
                    syntax[i].invalid = invalid;
                }
            }
            if !tentative && competing {
                for &open in &brackets {
                    syntax[open].mate = 0;
                    syntax[open].link_end = 0;
                }
            }
            brackets.clear();
        }
        Self {
            word,
            syntax,
            trailing_closers: word.trim_end_matches([')', ']', '}']).len(),
            links: 0,
        }
    }

    fn atom(&self, start: usize, end: usize) -> (usize, Option<(usize, usize)>) {
        let bytes = self.word.as_bytes();
        let mut i = start;
        while i < end && !separator(bytes[i]) {
            let close = self.syntax[i].mate;
            if close == 0 || close >= end || closer(bytes[i]) {
                i += 1;
                continue;
            }
            let quoted = quote_kind(bytes[i]).is_some();
            if i == start || bytes[i] == b'(' || starts_code_assignment(&self.word[start..i]) {
                let mut after = close + 1;
                if quoted && after < end && closer(bytes[after]) {
                    after = after.max(self.syntax[after].mate);
                }
                let boundary = |at| at == end || (at < end && separator(bytes[at]));
                // A quote can end before an orphan closer from a preceding whitespace token.
                let orphan = |at| quoted && end == bytes.len() && at == self.trailing_closers;
                let at = if boundary(after) || orphan(after) {
                    after
                } else {
                    code_postfix(self.word, after).unwrap_or(after)
                };
                if boundary(at) {
                    return (at, Some((i, close)));
                }
                if orphan(at) {
                    return (end, Some((i, close)));
                }
            }
            i = close + 1;
        }
        (i, None)
    }

    fn emit(&mut self, target: &str) {
        let start = target.as_ptr() as usize - self.word.as_ptr() as usize;
        self.syntax[start].link_end = start + target.len();
        self.links += 1;
    }

    fn finish_bare(&mut self, frame: &mut CodeFrame<'a>) {
        if let Some(Bare { target: Some(target), .. }) = frame.bare.take() {
            self.emit(target);
            frame.list = true;
        }
    }

    fn bare(&mut self, frame: &mut CodeFrame<'a>, end: usize) {
        let start = frame.next;
        let value = &self.word[start..end];
        let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
        if (frame.list || frame.bare.as_ref().is_some_and(|bare| bare.target.is_some()))
            && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
        {
            self.finish_bare(frame);
            return;
        }
        // Only the newest chunk can supply the suffix; validity of its path prefix is O(1).
        let chunk = value.trim_end_matches(['.', '!', '*', '~'])
            .trim_end_matches(['.', '!', ':']);
        let tail = code_number(chunk).map(|(prefix, line)| {
            let (path, line) = code_number(prefix).unwrap_or((prefix, line));
            (start + path.len(), start + chunk.len(), line)
        });
        let target = |at| {
            let (path_end, end, line) = tail?;
            if line == 0 || path_end <= at {
                return None;
            }
            let byte = &self.syntax[path_end - 1];
            let path = &self.word[at..path_end];
            (byte.invalid <= at
                && (byte.marker > at || path.as_bytes()[0].is_ascii_uppercase())
                && !["http://", "https://"].iter().any(|scheme|
                    path.strip_prefix(scheme).is_some_and(|host| !host.is_empty())))
                .then(|| &self.word[at..end])
        };
        let right = target(start);
        if let Some(before) = &mut frame.bare {
            // A quoted fragment can supply the missing path, not absorb another target.
            if right.is_none() || (!before.quoted && before.target.is_none()) {
                let joined = target(before.start);
                if joined.is_some() || (before.target.is_none() && right.is_none()) {
                    before.target = joined;
                    return;
                }
            }
            self.finish_bare(frame);
        }
        frame.bare = Some(Bare { start, target: right, quoted: false });
    }

    fn parse(mut self) -> Vec<CodeByte> {
        let bytes = self.word.as_bytes();
        let mut frame = CodeFrame { next: 0, end: bytes.len(), bare: None, list: false };
        let mut parents = Vec::new();
        loop {
            let end;
            if frame.next == frame.end {
                self.finish_bare(&mut frame);
                let Some((parent, after, links)) = parents.pop() else { break; };
                frame = parent;
                end = after;
                if links != self.links {
                    self.finish_bare(&mut frame);
                    frame.list = true;
                } else {
                    self.bare(&mut frame, end);
                }
            } else {
                let (after, wrapper) = self.atom(frame.next, frame.end);
                end = after;
                match wrapper {
                    Some((open, close)) if quote_kind(bytes[open]).is_none() => {
                        // A final group with no postfix or pending bare item needs no return frame.
                        if end != frame.end || end != close + 1 || frame.bare.is_some() {
                            parents.push((frame, end, self.links));
                        }
                        frame = CodeFrame { next: open + 1, end: close, bare: None, list: true };
                        continue;
                    }
                    Some((open, close)) => {
                        if let Some(link) = code_link(&self.word[open + 1..close]) {
                            self.finish_bare(&mut frame);
                            self.emit(link);
                            frame.list = true;
                        } else {
                            if frame.bare.as_ref().is_some_and(|bare| bare.target.is_some()) {
                                self.finish_bare(&mut frame);
                            }
                            frame.bare.get_or_insert(Bare {
                                start: frame.next, target: None, quoted: true,
                            }).quoted = true;
                        }
                    }
                    None => self.bare(&mut frame, end),
                }
            }
            frame.next = end + usize::from(end < frame.end && separator(bytes[end]));
        }
        self.syntax
    }
}

fn starts_code_assignment(prefix: &str) -> bool {
    // An identifier can introduce a wrapped value; `=` in a path is filename punctuation.
    let Some(lhs) = prefix.strip_suffix('=') else { return false; };
    lhs.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_').is_empty()
        && lhs.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
}

fn valid_code_target(target: &str) -> bool {
    file_line(target).is_some_and(|(path, _)| !path.contains("::"))
}

fn code_link(word: &str) -> Option<&str> {
    let (target, _) = code_target(word)?;
    valid_code_target(target).then_some(target)
}

fn code_target(word: &str) -> Option<(&str, Option<usize>)> {
    let word = word.trim_end_matches(['.', ',', ';', '!', '*', '~']);
    let target = word.trim_end_matches([')', ']', '}']);
    let closing = &word[target.len()..];
    let target = target.trim_end_matches(['.', ',', ';', '!', ':']);
    let (prefix, _) = target.rsplit_once(':')?;

    // Only an opener paired with a closer after the line number can be wrapper syntax.
    let mut before = prefix.bytes().enumerate().rev();
    let mut start = None;
    let mut outer = None;
    for close in closing.bytes() {
        let open = match close {
            b')' => b'(',
            b']' => b'[',
            _ => b'{',
        };
        let mut depth = 0usize;
        loop {
            let (i, byte) = before.next()?;
            if byte == close {
                depth += 1;
            } else if byte == open {
                if depth == 0 {
                    start.get_or_insert(i + 1);
                    outer = Some(i);
                    break;
                }
                depth -= 1;
            }
        }
    }
    Some((&target[start.unwrap_or(0)..], outer))
}

pub(super) fn link_at(text: &str, byte: usize) -> Option<&str> {
    links(text, false).find(|target| {
        let start = target.as_ptr() as usize - text.as_ptr() as usize;
        (start..start + target.len()).contains(&byte)
    })
}

// These are paths on the board host, not necessarily on the client's OS.
fn absolute(path: &str) -> bool {
    path.starts_with(['/', '\\'])
        || matches!(path.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
}

fn resolved<'a>(path: &'a str, root: &str) -> Cow<'a, str> {
    if absolute(path) || root.is_empty() {
        path.into()
    } else {
        format!("{}/{path}", root.trim_end_matches(['/', '\\'])).into()
    }
}

fn normalized(path: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    for part in path
        .split(['/', '\\'])
        .filter(|part| !matches!(*part, "" | "."))
    {
        if part != ".." || parts.last().is_none_or(|last| *last == "..") {
            parts.push(part);
        } else {
            parts.pop();
        }
    }
    parts
}

enum Origin<'a> {
    Directory(Option<&'a str>),
    Note(&'a str),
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
        self.tool == Tool::Select
            && !self.space_down
            && self.drag.is_none()
            && !self.drawer
            && self.open_menu.is_none()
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
                    )
                })
                .is_some_and(|object| object.id == id)
    }

    pub(super) fn open_content_link(
        &mut self,
        target: &str,
        root: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.follow_content_link(target, Origin::Directory(root), window, cx);
    }

    pub(super) fn open_note_content_link(
        &mut self,
        source: &str,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.follow_content_link(target, Origin::Note(source), window, cx);
    }

    fn follow_content_link(
        &mut self,
        target: &str,
        origin: Origin<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if web(target) {
            cx.open_url(target);
        } else if let Some((path, line)) = file_line(target) {
            self.jump_code(path, line, origin, window, cx);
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
        };
        let wanted = reference.is_none().then(|| normalized(&destination));
        let existing = scene.on_board().find_map(|object| {
            let wanted = wanted.as_ref()?;
            if object.kind != Kind::Code || !object.live_code_source || object.archived() {
                return None;
            }
            let file = resolved(
                object.title(),
                object.file_root.as_deref().unwrap_or(&scene.root),
            );
            if &normalized(&file) != wanted {
                return None;
            }
            Some((object.id.clone(), object.drawable_frame()?))
        });
        let epoch = scene.epoch;
        if let Some((id, frame)) = existing {
            self.release_composer();
            self.show_link_target(&id, frame, window);
            self.code.jump(&id, line);
            self.keyboard.focus(window, cx);
        } else if !self.edits.busy() {
            let path = destination.into_owned();
            let reference = reference.cloned();
            let viewport = self.viewport(window);
            let [x, y] = self.camera.world(center(viewport));
            let frame = Frame {
                x: x - 300.,
                y: y - 190.,
                w: 600.,
                h: 380.,
            };
            self.leave_tile(window, cx);
            let edit = self
                .edits
                .author(epoch, EditAction::CreateCode { frame, path, line, reference });
            self.send_edit(edit);
        }
        cx.notify();
    }
}

#[cfg(test)]
pub(super) const CODE_LINK_CASES: &[(&str, &[(&str, &str, usize)])] = {
    const LIB: &[(&str, &str, usize)] = &[("src/lib.rs:7", "src/lib.rs", 7)];
    const ONEIL: &[(&str, &str, usize)] = &[("src/O'Neil.rs:7", "src/O'Neil.rs", 7)];
    const ROOT_PAIR: &[(&str, &str, usize)] = &[("a.rs:1", "a.rs", 1), ("b.rs:2", "b.rs", 2)];
    const SRC_PAIR: &[(&str, &str, usize)] = &[("src/a.rs:1", "src/a.rs", 1), ("src/b.rs:2", "src/b.rs", 2)];
    const LIB_OTHER: &[(&str, &str, usize)] = &[("src/lib.rs:7", "src/lib.rs", 7), ("other.rs:9", "other.rs", 9)];
    const OTHER_LIB: &[(&str, &str, usize)] = &[("other.rs:9", "other.rs", 9), ("src/lib.rs:7", "src/lib.rs", 7)];
    const BARE: &[(&str, &str, usize)] = &[("other.rs:9", "other.rs", 9), ("last.rs:5", "last.rs", 5)];
    const MIXED: &[(&str, &str, usize)] = &[("src/lib.rs:7", "src/lib.rs", 7), ("other.rs:9", "other.rs", 9), ("last.rs:5", "last.rs", 5)];
    const BRACKETED: (&str, &str, usize) = ("['old.rs:1','new'].rs:7", "['old.rs:1','new'].rs", 7);
    const SRC_A: (&str, &str, usize) = ("src/a.rs:1", "src/a.rs", 1);
    const PUNCT_COMMA: (&str, &str, usize) = ("src/a.rs:7,tail:9", "src/a.rs:7,tail", 9);
    const PUNCT_SEMI: (&str, &str, usize) = ("src/a.rs:7;tail:9", "src/a.rs:7;tail", 9);
    const SRC_B: (&str, &str, usize) = ("src/b.rs:2", "src/b.rs", 2);
    const BRACKET_FIELDS: (&str, &str, usize) = ("['old.rs:1','new',leaf].rs:7", "['old.rs:1','new',leaf].rs", 7);
    const OTHER: (&str, &str, usize) = ("other.rs:9", "other.rs", 9);
    const LAST: (&str, &str, usize) = ("last.rs:5", "last.rs", 5);
    const A: (&str, &str, usize) = ROOT_PAIR[0];
    const B: (&str, &str, usize) = ROOT_PAIR[1];
    const QUOTE_COMMA: (&str, &str, usize) = ("a,'b.rs:1", "a,'b.rs", 1);
    const QUOTE_SEMI: (&str, &str, usize) = ("a;'b.rs:1", "a;'b.rs", 1);
    const C: (&str, &str, usize) = ("c.rs:2", "c.rs", 2);
    &[
        ("['old','new'].rs:7", &[("['old','new'].rs:7", "['old','new'].rs", 7)]),
        ("['old.rs:1','new'].rs:7", &[("['old.rs:1','new'].rs:7", "['old.rs:1','new'].rs", 7)]),
        ("['old.rs:1'].rs:7", &[("['old.rs:1'].rs:7", "['old.rs:1'].rs", 7)]),
        ("[a]['old.rs:1']:42", &[("[a]['old.rs:1']:42", "[a]['old.rs:1']", 42)]),
        ("src/schema['old.rs:1']:42", &[("src/schema['old.rs:1']:42", "src/schema['old.rs:1']", 42)]),
        ("src/schema['old','new'].rs:7", &[("src/schema['old','new'].rs:7", "src/schema['old','new'].rs", 7)]),
        ("src/O'Neil.rs:7", ONEIL),
        (r#""src/O'Neil.rs:7""#, ONEIL),
        ("'src/O'Neil.rs:7'", ONEIL),
        ("['src/O']Neil.rs:7']:42", &[("src/O']Neil.rs:7", "src/O']Neil.rs", 7)]),
        ("'src/bar.rs:7'", &[("src/bar.rs:7", "src/bar.rs", 7)]),
        (r#""src/bar.rs:7""#, &[("src/bar.rs:7", "src/bar.rs", 7)]),
        (r#""src/lib.rs:7":42"#, LIB),
        (r#"["src/lib.rs:7"]:42"#, LIB),
        (r#"["src/lib].rs:7"]:42"#, &[("src/lib].rs:7", "src/lib].rs", 7)]),
        (r#"("src/lib.rs:7"):42"#, LIB),
        (r#"{"src/lib.rs:7"}:42"#, LIB),
        (r#"(["src/lib.rs:7"]):42"#, LIB),
        (r#"(path="src/lib.rs:7"):42"#, LIB),
        (r#"["src/lib.rs:7",other]:42"#, LIB),
        ("['src/lib.rs:7']:42", LIB),
        ("[`src/lib.rs:7`]:42", LIB),
        ("[src/lib.rs:7]", LIB),
        (r#"["a.rs:1","b.rs:2"]"#, ROOT_PAIR),
        (r#"["a.rs:1","b.rs:2"]:42"#, ROOT_PAIR),
        (r#"["a.rs:1",'b.rs:2']:42"#, ROOT_PAIR),
        ("['a.rs:1','b.rs:2']", ROOT_PAIR),
        ("['a.rs:1','b.rs:2']:42", ROOT_PAIR),
        (r#"src/a.rs:1,"src/b.rs:2""#, SRC_PAIR),
        (r#"src/a.rs:1,"src/b.rs:2":42"#, SRC_PAIR),
        (r#"src/a.rs:1;"src/b.rs:2":42"#, SRC_PAIR),
        (r#""src/a.rs:1",["Makefile:2"]:42"#, &[("src/a.rs:1", "src/a.rs", 1), ("Makefile:2", "Makefile", 2)]),
        (r#"["Makefile:2"],"src/a.rs:1":42"#, &[("Makefile:2", "Makefile", 2), ("src/a.rs:1", "src/a.rs", 1)]),
        (r#"(["src/a.rs:1";{"Makefile:2"}]):42"#, &[("src/a.rs:1", "src/a.rs", 1), ("Makefile:2", "Makefile", 2)]),
        (r#"["src/lib.rs:7",other.rs:9]:42"#, LIB_OTHER),
        (r#"["src/lib.rs:7",other.rs:9]"#, LIB_OTHER),
        (r#"["src/lib.rs:7";other.rs:9]"#, LIB_OTHER),
        (r#"[other.rs:9,"src/lib.rs:7"]:42"#, OTHER_LIB),
        (r#"[other.rs:9,"src/lib.rs:7"]"#, OTHER_LIB),
        (r#"[other.rs:9;"src/lib.rs:7"]"#, OTHER_LIB),
        (r#"["src/lib.rs:7",other.rs:9,last.rs:5]:42"#, MIXED),
        (r#"["src/lib.rs:7",other.rs:9,last.rs:5]"#, MIXED),
        (r#"["src/lib.rs:7";other.rs:9;last.rs:5]:42"#, MIXED),
        (r#"["src/lib.rs:7";other.rs:9;last.rs:5]"#, MIXED),
        ("[other.rs:9,last.rs:5]", BARE),
        ("[other.rs:9;last.rs:5]", BARE),
        ("[[other.rs:9;last.rs:5]]:42", BARE),
        ("other.rs:9,last.rs:5", BARE),
        ("[part:9,other;fragment.rs:5,last.rs:7:2]", &[("part:9,other;fragment.rs:5", "part:9,other;fragment.rs", 5), ("last.rs:7:2", "last.rs", 7)]),
        (r#"[{"src/lib.rs:7";other.rs:9}]:42"#, &[("src/lib.rs:7", "src/lib.rs", 7), ("other.rs:9", "other.rs", 9)]),
        (r#"[[other.rs:9;'src/lib.rs:7']]:42"#, &[("other.rs:9", "other.rs", 9), ("src/lib.rs:7", "src/lib.rs", 7)]),
        (r#"[["src/lib.rs:7"],,other.rs:9]:42"#, &[("src/lib.rs:7", "src/lib.rs", 7), (",other.rs:9", ",other.rs", 9)]),
        (r#""src/a.rs:1",['old.rs:1','new'].rs:7"#, &[SRC_A, BRACKETED]),
        (r#"['old.rs:1','new'].rs:7,"src/a.rs:1""#, &[BRACKETED, SRC_A]),
        ("['old.rs:1','new'].rs:7;'src/a.rs:1'", &[BRACKETED, SRC_A]),
        ("['old.rs:1','new'].rs:7,src/a.rs:1", &[BRACKETED, SRC_A]),
        (r#"[['old.rs:1','new'].rs:7,"src/a.rs:1"]"#, &[BRACKETED, SRC_A]),
        ("['old.rs:1','new']].rs:7", &[("['old.rs:1','new']].rs:7", "['old.rs:1','new']].rs", 7)]),
        ("src/a.rs:7,tail:9", &[PUNCT_COMMA]),
        ("src/a.rs:7;tail:9", &[PUNCT_SEMI]),
        ("[src/a.rs:7,tail:9]", &[PUNCT_COMMA]),
        ("[{src/a.rs:7;tail:9}]:42", &[PUNCT_SEMI]),
        (r#"["src/b.rs:2",src/a.rs:7,tail:9]:42"#, &[SRC_B, PUNCT_COMMA]),
        (r#"[src/a.rs:7;tail:9;"src/b.rs:2"]:42"#, &[PUNCT_SEMI, SRC_B]),
        (r#"foo("src/a.rs:1"),"src/b.rs:2""#, SRC_PAIR),
        (r#"foo("src/a.rs:1"),bar("src/b.rs:2")"#, SRC_PAIR),
        (r#"foo(bar("src/a.rs:1"),other.rs:9)"#, &[SRC_A, OTHER]),
        (r#"["src/b.rs:2";foo("src/a.rs:1")]:42"#, &[SRC_B, SRC_A]),
        (r#"{bar("src/b.rs:2");foo(bar("src/a.rs:1");other.rs:9)}:42"#, &[SRC_B, SRC_A, OTHER]),
        (r#"foo("src/a.rs:1");"src/b.rs:2":42"#, SRC_PAIR),
        (r#"['old.rs:1','new',leaf].rs:7,"src/a.rs:1""#, &[BRACKET_FIELDS, SRC_A]),
        (r#""src/a.rs:1",['old.rs:1','new',leaf].rs:7"#, &[SRC_A, BRACKET_FIELDS]),
        ("['old.rs:1','new',leaf].rs:7;'src/a.rs:1'", &[BRACKET_FIELDS, SRC_A]),
        (r#"([{['old.rs:1','new',leaf].rs:7;"src/a.rs:1"}]):42"#, &[BRACKET_FIELDS, SRC_A]),
        (r#"["src/a.rs:1";['old.rs:1','new',leaf].rs:7]:42"#, &[SRC_A, BRACKET_FIELDS]),
        ("['old.rs:1','new,leaf].rs:7,'src/a.rs:1'", &[
            ("['old.rs:1','new,leaf].rs:7", "['old.rs:1','new,leaf].rs", 7), SRC_A
        ]),
        (r#"["src/lib.rs:7",[other.rs:9],last.rs:5]"#, MIXED),
        ("[[other.rs:9],last.rs:5]", BARE),
        (r#"[("src/lib.rs:7"),(other.rs:9)]"#, LIB_OTHER),
        (r#"[last.rs:5;[other.rs:9];"src/lib.rs:7"]:42"#, &[LAST, OTHER, LIB[0]]),
        (r#"[{last.rs:5};(([other.rs:9]));"src/lib.rs:7"]"#, &[LAST, OTHER, LIB[0]]),
        (r#"[[("src/lib.rs:7");(other.rs:9)];last.rs:5]:42"#, MIXED),
        ("[[other.rs]]:42", &[("[[other.rs]]:42", "[[other.rs]]", 42)]),
        ("f(a.rs:1,2)", &[A]),
        ("f(2;a.rs:1)", &[A]),
        ("[a.rs:1,2]:42", &[A]),
        ("[{+2;a.rs:1}]:42", &[A]),
        ("[a.rs:1;0:0]:42", &[A]),
        ("[a.rs:1,-2,b.rs:2]:42", ROOT_PAIR),
        (r#"[a.rs:1,"n:1",b.rs:2]"#, ROOT_PAIR),
        (r#"{[b.rs:2;'n:1';a.rs:1]}:42"#, &[B, A]),
        (r#"[a.rs:1;"label":42;2]:42"#, &[A]),
        (r#"["n:1",a.rs:1]:42"#, &[A]),
        ("x=[a.rs:1]", &[A]),
        (r#"x=["a.rs:1","b.rs:2"]"#, ROOT_PAIR),
        (r#"x={a.rs:1};"b.rs:2""#, ROOT_PAIR),
        (r#"["b.rs:2";_x1={x=[a.rs:1]:42}]:42"#, &[B, A]),
        (r#"x={'a.rs:1';b.rs:2}:42"#, ROOT_PAIR),
        ("x=[a.rs:1].rs:42", &[("x=[a.rs:1].rs:42", "x=[a.rs:1].rs", 42)]),
        ("x={a.rs:1}.rs:42", &[("x={a.rs:1}.rs:42", "x={a.rs:1}.rs", 42)]),
        ("src/x=[a.rs:1]:42", &[("src/x=[a.rs:1]:42", "src/x=[a.rs:1]", 42)]),
        ("'a,'b.rs:1'", &[QUOTE_COMMA]),
        ("'a='b.rs:1'", &[("a='b.rs:1", "a='b.rs", 1)]),
        ("'a];'b.rs:1'", &[("a];'b.rs:1", "a];'b.rs", 1)]),
        (r#"["c.rs:2";'a;'b.rs:1']:42"#, &[C, QUOTE_SEMI]),
        (r#"{['a,'b.rs:1',"c.rs:2"]}:42"#, &[QUOTE_COMMA, C]),
        ("x={'c.rs:2';'a='b.rs:1'}:42", &[C, ("a='b.rs:1", "a='b.rs", 1)]),
        (r#"["a,"b.rs:1";"c.rs:2"]:42"#, &[("a,\"b.rs:1", "a,\"b.rs", 1), C]),
        ("[`a;`b.rs:1`;`c.rs:2`]:42", &[("a;`b.rs:1", "a;`b.rs", 1), C]),
        ("['old.rs:1','new',leaf].rs:7,'src/a.rs:1'", &[BRACKET_FIELDS, SRC_A]),
        ("['[x].rs:7,'b.rs:2'", &[("['[x].rs:7", "['[x].rs", 7), B]),
        ("['[x].rs:7,'b.rs:2']:42", &[("'[x].rs:7", "'[x].rs", 7), B]),
        ("[{\"[x].rs:7;\"b.rs:2\"}]:42", &[(r#""[x].rs:7"#, r#""[x].rs"#, 7), B]),
        ("['open.rs:7,'b.rs:2']", &[("'open.rs:7", "'open.rs", 7), B]),
        ("{'[x].rs:7;'b.rs:2'", &[("{'[x].rs:7", "{'[x].rs", 7), B]),
        ("['a];'b.rs:1']:42", &[("a];'b.rs:1", "a];'b.rs", 1)]),
        ("['a];'b.rs:1']", &[("a];'b.rs:1", "a];'b.rs", 1)]),
        ("['a],'b.rs:1']:42", &[("a],'b.rs:1", "a],'b.rs", 1)]),
        ("['a,'b.rs:1']", &[QUOTE_COMMA]),
        ("([a.rs:1];'b);'c.rs:2'):42", &[A, ("b);'c.rs:2", "b);'c.rs", 2)]),
        ("1,2.rs:7", &[("1,2.rs:7", "1,2.rs", 7)]),
        ("1;2.rs:7", &[("1;2.rs:7", "1;2.rs", 7)]),
        ("1;Makefile:7", &[("Makefile:7", "Makefile", 7)]),
        ("[2,a.rs:1]", &[A]),
        ("a.rs:1,2,b.rs:3", &[A, ("b.rs:3", "b.rs", 3)]),
        ("'a.rs',tail:9", &[("'a.rs',tail:9", "'a.rs',tail", 9)]),
        (r#""a.rs";tail:9"#, &[(r#""a.rs";tail:9"#, r#""a.rs";tail"#, 9)]),
        ("[`a.rs`,tail:9]:42", &[("`a.rs`,tail:9", "`a.rs`,tail", 9)]),
        ("['a.rs',tail:9]", &[("'a.rs',tail:9", "'a.rs',tail", 9)]),
        ("[a.rs:1,'x.rs',b.rs:2]", ROOT_PAIR),
        (r#""a.rs",b.rs:2"#, &[B]),
        (r#"a.rs:1,"n:1""#, &[A]),
        ("['a.rs:1,'n:2']:42", &[("a.rs:1,'n:2", "a.rs:1,'n", 2)]),
        ("['a.rs:1,('b.rs:2')]:42", &[("'a.rs:1", "'a.rs", 1), B]),
        ("['a.rs:1,('b.rs:2','c.rs:3')]:42", &[("'a.rs:1", "'a.rs", 1), B, ("c.rs:3", "c.rs", 3)]),
        ("['a.rs:1,('b.rs:2']:42", &[("a.rs:1,('b.rs:2", "a.rs:1,('b.rs", 2)]),
        ("['a.rs:1,('n:2')]:42", &[("a.rs:1,('n:2", "a.rs:1,('n", 2)]),
        ("['a.rs:1],'n:2'", &[("'a.rs:1", "'a.rs", 1)]),
    ]
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_exclude_wrappers_and_keep_url_parentheses_and_column() {
        let text = "(src/tile.rs:32:9) [https://example.org/Foo_(bar)]. `bad.rs:0`";
        assert_eq!(
            links(text, false).collect::<Vec<_>>(),
            ["src/tile.rs:32:9", "https://example.org/Foo_(bar)"]
        );
        assert_eq!(
            file_line(link_at(text, 6).unwrap()),
            Some(("src/tile.rs", 32))
        );
        assert_eq!(link_at(text, 0), None);
    }

    #[test]
    fn code_links_keep_filename_punctuation_but_strip_wrappers() {
        let text = "src/foo(bar).rs:7 foo(src/bar.rs:7) call([src/foo[bar]{baz}=v.rs:8:2]) (test).rs:9 call(Makefile:1)";
        assert_eq!(
            links(text, true).map(|target| file_line(target).unwrap()).collect::<Vec<_>>(),
            [
                ("src/foo(bar).rs", 7),
                ("src/bar.rs", 7),
                ("src/foo[bar]{baz}=v.rs", 8),
                ("(test).rs", 9),
                ("Makefile", 1),
            ]
        );
    }

    #[test]
    fn code_link_quotes_enclose_targets_without_splitting_filenames() {
        let text = r#"src/O'Neil.rs:7 call('src/O'Neil.rs:7') "src/O"Neil.rs:8" `src/O`Neil.rs:9` path='src/bar.rs:7'
            call('label', 'src/a.rs:1') call('src/b.rs:2','src/c.rs:3') src/foo("bar").rs:7 'src/O''Neil.rs:7'"#;
        assert_eq!(links(text, true).collect::<Vec<_>>(), [
            "src/O'Neil.rs:7", "src/O'Neil.rs:7", "src/O\"Neil.rs:8", "src/O`Neil.rs:9", "src/bar.rs:7",
            "src/a.rs:1", "src/b.rs:2", "src/c.rs:3", "src/foo(\"bar\").rs:7", "src/O''Neil.rs:7",
        ]);
    }

    #[test]
    fn quoted_code_links_stop_before_an_external_number_and_keep_inner_quotes() {
        let text = r#""src/lib.rs:7":42 call("src/lib.rs:7":42) path="src/lib.rs:7":42 src/O'Neil.rs:7
            src/schema['old','new'].rs:7 call(src/schema['old.rs:1','new'].rs:7)
            src/schema['old.rs:1']:42 call(src/schema['old.rs:1']:42) src/schema='old.rs:1':42"#;
        assert_eq!(
            links(text, true).map(|label| (label, file_line(label).unwrap())).collect::<Vec<_>>(),
            [
                ("src/lib.rs:7", ("src/lib.rs", 7)),
                ("src/lib.rs:7", ("src/lib.rs", 7)),
                ("src/lib.rs:7", ("src/lib.rs", 7)),
                ("src/O'Neil.rs:7", ("src/O'Neil.rs", 7)),
                ("src/schema['old','new'].rs:7", ("src/schema['old','new'].rs", 7)),
                ("src/schema['old.rs:1','new'].rs:7", ("src/schema['old.rs:1','new'].rs", 7)),
                ("src/schema['old.rs:1']:42", ("src/schema['old.rs:1']", 42)),
                ("src/schema['old.rs:1']:42", ("src/schema['old.rs:1']", 42)),
                ("src/schema='old.rs:1':42", ("src/schema='old.rs:1'", 42)),
            ]
        );
    }

    #[test]
    fn code_link_quote_ownership_distinguishes_paths_from_wrappers_and_lists() {
        for &(text, expected) in CODE_LINK_CASES {
            assert_eq!(
                links(text, true).map(|label| {
                    let (path, line) = file_line(label).unwrap();
                    (label, path, line)
                }).collect::<Vec<_>>(),
                expected,
                "{text}"
            );
        }
    }

    #[test]
    fn code_value_boundaries_generalize_across_delimiters() {
        fn check(text: &str, expected: &[(&str, &str, usize)]) {
            let actual = links(text, true).map(|label| {
                let (path, line) = file_line(label).unwrap();
                (label, path, line)
            }).collect::<Vec<_>>();
            assert_eq!(actual, expected, "{text}");
        }

        for quote in ['\'', '"', '`'] {
            for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
                for sep in [',', ';'] {
                    let unfinished_path = format!("{open}{quote}[x].rs");
                    let unfinished = format!("{unfinished_path}:7");
                    check(&format!("{unfinished}{sep}{quote}b.rs:2{quote}"),
                        &[(&unfinished, &unfinished_path, 7), ("b.rs:2", "b.rs", 2)]);
                    let unfinished_path = format!("{quote}[x].rs");
                    let unfinished = format!("{unfinished_path}:7");
                    check(&format!("[x={open}{unfinished}{sep}{quote}b.rs:2{quote}{close}]:42"),
                        &[(&unfinished, &unfinished_path, 7), ("b.rs:2", "b.rs", 2)]);
                    for inside in [format!("{close}{sep}"), sep.to_string(), "=".to_owned()] {
                        let path = format!("a{inside}{quote}b.rs");
                        let label = format!("{path}:1");
                        for postfix in ["", ":42"] {
                            check(&format!("x={open}{quote}{label}{quote}{close}{postfix}"),
                                &[(&label, &path, 1)]);
                        }
                        check(&format!("[a.rs:1{sep}x={open}{quote}{label}{quote}{close}]:42"),
                            &[("a.rs:1", "a.rs", 1), (&label, &path, 1)]);
                    }
                    let path = format!("{quote}a.rs{quote}{sep}tail");
                    let label = format!("{path}:9");
                    check(&label, &[(&label, &path, 9)]);
                    check(&format!("[x={open}{label}{close}]:42"), &[(&label, &path, 9)]);
                    check(&format!("{open}{quote}a.rs{quote}{sep}b.rs:2{close}:42"),
                        &[("b.rs:2", "b.rs", 2)]);
                    check(&format!("{open}a.rs:1{sep}{quote}x.rs{quote}{sep}b.rs:2{close}:42"),
                        &[("a.rs:1", "a.rs", 1), ("b.rs:2", "b.rs", 2)]);
                    check(&format!("{open}+2{sep}a.rs:1{sep}-2{close}:42"), &[("a.rs:1", "a.rs", 1)]);
                    let path = format!("+1{sep}2.rs");
                    check(&format!("{path}:7"), &[(&format!("{path}:7"), &path, 7)]);

                    let left_path = format!("{quote}a.rs");
                    let left = format!("{left_path}:1");
                    let recovered = [(&*left, &*left_path, 1), ("b.rs:2", "b.rs", 2)];
                    let filename = |prefix: &str, right: &str| format!("a.rs:1{sep}{prefix}{quote}{right}");
                    let unwrapped = filename("", "n");
                    let label = format!("{unwrapped}:2");
                    check(&format!("{quote}{label}{quote}"), &[(&label, &unwrapped, 2)]);
                    for postfix in ["", ":42"] {
                        let check_wrapped = |body: &str, expected: &[(&str, &str, usize)]| {
                            check(&format!("{open}{left}{sep}{body}{close}{postfix}"), expected);
                            check(&format!("{{{open}{left}{sep}{body}{close}}}{postfix}"), expected);
                        };
                        check_wrapped(&format!("{quote}n:2{quote}"), &[(&label, &unwrapped, 2)]);
                        check_wrapped(&format!("{quote}b.rs:2{quote}"), &recovered);
                        for (prefix, tail) in [
                            ("(", ")"), ("[", "]"), ("{", "}"), ("((", "))"),
                            ("f(", ")"), ("x=(", ")"), ("x=[", "]"), ("x={", "}"),
                            ("(", "):9"),
                        ] {
                            check_wrapped(&format!("{prefix}{quote}b.rs:2{quote}{tail}"), &recovered);
                            let path = filename(prefix, "n");
                            check_wrapped(&format!("{prefix}{quote}n:2{quote}{tail}"),
                                &[(&format!("{path}:2"), &path, 2)]);
                        }
                        check_wrapped(&format!("(x{sep}{quote}b.rs:2{quote})"), &recovered);
                        check_wrapped(&format!("({quote}b.rs:2{quote}{sep}{quote}c.rs:3{quote})"),
                            &[recovered[0], recovered[1], ("c.rs:3", "c.rs", 3)]);
                        for prefix in ["(", "[", "{"] {
                            for right in ["b.rs", "n"] {
                                let path = filename(prefix, right);
                                let body = format!("{prefix}{quote}{right}:2{quote}");
                                let label = format!("{path}:2");
                                check_wrapped(&body, &[(&label, &path, 2)]);
                                check(&format!("{open}{open}{left}{sep}{body}{close}{close}{postfix}"),
                                    &[(&label, &path, 2)]);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn code_link_wrappers_and_lists_scale_linearly() {
        use std::time::{Duration, Instant};

        let nested = format!("{}\"src/lib.rs:7\"{}:42", "[".repeat(8192), "]".repeat(8192));
        let list = format!("[{}'a.rs:1']:42", "'a.rs:1',".repeat(4095));
        for (name, text, label, destination, count) in [
            ("8192 nested brackets", nested, "src/lib.rs:7", ("src/lib.rs", 7), 1),
            ("4096 quoted items", list, "a.rs:1", ("a.rs", 1), 4096),
        ] {
            let fastest = (0..5).map(|_| {
                let start = Instant::now();
                let actual: Vec<_> = links(std::hint::black_box(&text), true).collect();
                let elapsed = start.elapsed();
                assert_eq!(actual.len(), count, "{name}");
                assert!(actual.iter().all(|&link| link == label && file_line(link) == Some(destination)), "{name}");
                elapsed
            }).min().unwrap();
            eprintln!("{name}: {fastest:?} (best of 5)");
            let limit = if cfg!(debug_assertions) { 20 } else { 2 };
            assert!(fastest < Duration::from_millis(limit), "{name}: {fastest:?}");
        }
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
        assert_eq!(resolved("D:\\repo\\lib.rs", "/other"), "D:\\repo\\lib.rs");
    }
}
