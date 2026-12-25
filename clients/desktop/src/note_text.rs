//! The text of a note as it is typed: its own undo, and what Markdown asks of the keys. Enter goes
//! on with a list, Tab moves an item in, and a click ticks a task.

use crate::text_input::{Doc, Shape, TextInput};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// The most steps that undo goes back.
const STEPS: usize = 1000;
/// A longer line is laid out in parts, so that typing in it lays out no more than one of them.
const PART: usize = 4096;

/// A text and what undo needs to go back in it.
#[derive(Clone)]
pub(super) struct Text {
    input: TextInput,
    undo: Vec<Vec<Swap>>,
    redo: Vec<Vec<Swap>>,
    /// Whether typing or erasing can go on with the last step.
    open: bool,
}

/// `new` went into the text at `at`, in place of `old`.
#[derive(Clone)]
struct Swap {
    at: usize,
    old: String,
    new: String,
}

impl Text {
    pub(super) fn new(text: String, shape: Shape, limit: usize) -> Self {
        Self { input: TextInput::limited(text, shape, limit), undo: Vec::new(), redo: Vec::new(), open: false }
    }

    pub(super) fn text(&self) -> &str {
        self.input.text()
    }

    /// Replaces all of the text by what someone else made of it: the caret stays with what is around
    /// it, or at its line and column in what changed, and there is nothing to undo.
    pub(super) fn follow(&mut self, text: &str) {
        let (range, new) = difference(self.input.text(), text);
        let caret = self.input.caret();
        let place = range.contains(&caret).then(|| {
            let before = &self.input.text()[..caret];
            (before.matches('\n').count(), caret - before.rfind('\n').map_or(0, |at| at + 1))
        });
        self.input.replace_preserving_view(range, new);
        if let Some((row, column)) = place {
            let start = match row {
                0 => 0,
                row => text.match_indices('\n').nth(row - 1).map_or(text.len(), |(at, _)| at + 1),
            };
            let caret = text.floor_char_boundary((start + column).min(line_at(text, start).end));
            self.input.select(caret..caret);
        }
        self.undo.clear();
        self.redo.clear();
        self.open = false;
    }

    /// Takes back the last step, or does the last one that was taken back again. Returns whether
    /// there was one.
    pub(super) fn step(&mut self, redo: bool) -> bool {
        let (from, to) = if redo { (&mut self.redo, &mut self.undo) } else { (&mut self.undo, &mut self.redo) };
        let Some(step) = from.pop() else { return false };
        let mut swap = |swap: &Swap| {
            let (old, new) = if redo { (&swap.old, &swap.new) } else { (&swap.new, &swap.old) };
            self.input.replace_preserving_view(swap.at..swap.at + old.len(), new);
            let caret = swap.at + new.len();
            self.input.select(caret..caret);
        };
        if redo {
            step.iter().for_each(&mut swap);
        } else {
            step.iter().rev().for_each(&mut swap);
        }
        to.push(step);
        self.open = false;
        true
    }

    fn record(&mut self, swap: Swap, joins: bool) {
        self.redo.clear();
        self.open = true;
        match self.undo.last_mut().filter(|_| joins) {
            Some(step) => step.push(swap),
            None => {
                if self.undo.len() == STEPS {
                    self.undo.remove(0);
                }
                self.undo.push(vec![swap]);
            }
        }
    }
}

impl Doc for Text {
    type Paste = String;

    fn input(&self) -> &TextInput {
        &self.input
    }

    fn input_mut(&mut self) -> &mut TextInput {
        &mut self.input
    }

    /// Erasing on from where the last erase ended is one step with it.
    fn removing(&mut self, range: Range<usize>) {
        let gone = &self.input.text()[range.clone()];
        let single = gone.graphemes(true).nth(1).is_none();
        if let Some(last) = self.undo.last_mut().and_then(|step| step.last_mut())
            && last.new.is_empty() && single && self.open
        {
            if range.end == last.at {
                last.old.insert_str(0, gone);
                last.at = range.start;
                return;
            }
            if range.start == last.at {
                last.old.push_str(gone);
                return;
            }
        }
        let swap = Swap { at: range.start, old: gone.to_owned(), new: String::new() };
        self.record(swap, false);
    }

    /// What goes in place of what just went is one step with that. A word is one step, and so is a
    /// paste.
    fn inserted(&mut self, at: usize, len: usize, paste: Option<&String>) {
        let text = &self.input.text()[at..at + len];
        if let Some(last) = self.undo.last_mut().and_then(|step| step.last_mut())
            && paste.is_none() && self.open && at == last.at + last.new.len()
            && !text.contains('\n') && !last.new.ends_with('\n')
            && !(last.new.ends_with(char::is_whitespace) && !text.starts_with(char::is_whitespace))
        {
            last.new.push_str(text);
            return;
        }
        let swap = Swap { at, old: String::new(), new: text.to_owned() };
        let replaces = self.open && self.undo.last().and_then(|step| step.last())
            .is_some_and(|last| last.at == at && last.new.is_empty());
        self.record(swap, replaces);
        self.open = paste.is_none();
    }
}

/// What of `old` differs from `new`, and what `new` has there.
fn difference<'a>(old: &str, new: &'a str) -> (Range<usize>, &'a str) {
    let start = old.char_indices().zip(new.chars()).find(|((_, a), b)| a != b)
        .map_or(old.len().min(new.len()), |((at, _), _)| at);
    let end: usize = old[start..].chars().rev().zip(new[start..].chars().rev())
        .take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum();
    (start..old.len() - end, &new[start..new.len() - end])
}

/// What a line of Markdown is, as the editor draws it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Prose,
    Heading(u8),
    /// A row of a table, whose columns line up only in letters of one width.
    Table,
    Rule,
    /// The line that opens or ends a block of code.
    Fence,
    Code,
}

/// A line, or a part of one too long to lay out whole: `at` is its bytes, without its line break.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Part {
    pub(super) at: Range<usize>,
    pub(super) kind: Kind,
}

/// The lines of `text`, at least one. Without `markdown` they are all prose.
pub(super) fn parts(text: &str, markdown: bool) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    let mut start = 0;
    for line in text.split('\n') {
        let bare = line.strip_suffix('\r').unwrap_or(line);
        let kind = if markdown { kind(bare, &mut fence) } else { Kind::Prose };
        let mut from = 0;
        while bare.len() - from > PART {
            let head = &bare[from..bare.floor_char_boundary(from + PART)];
            let end = from + head.rfind(' ').map_or(head.len(), |at| at + 1);
            parts.push(Part { at: start + from..start + end, kind });
            from = end;
        }
        parts.push(Part { at: start + from..start + bare.len(), kind });
        start += line.len() + 1;
    }
    parts
}

fn kind(line: &str, fence: &mut Option<(u8, usize)>) -> Kind {
    let text = line.trim_start_matches([' ', '\t', '>']);
    let mark = text.bytes().next().filter(|mark| matches!(mark, b'`' | b'~'));
    let run = mark.map_or(0, |mark| text.bytes().take_while(|&byte| byte == mark).count());
    if let Some((open, length)) = *fence {
        if mark == Some(open) && run >= length && text[run..].trim().is_empty() {
            *fence = None;
            return Kind::Fence;
        }
        return Kind::Code;
    }
    if run >= 3 && !(mark == Some(b'`') && text[run..].contains('`')) {
        *fence = mark.map(|mark| (mark, run));
        return Kind::Fence;
    }
    let level = text.bytes().take_while(|&byte| byte == b'#').count();
    if (1..=6).contains(&level) && (text.len() == level || text[level..].starts_with([' ', '\t'])) {
        return Kind::Heading(level as u8);
    }
    if text.starts_with('|') {
        return Kind::Table;
    }
    let mut marks = text.bytes().filter(|byte| !matches!(byte, b' ' | b'\t'));
    if let Some(first @ (b'-' | b'*' | b'_')) = marks.next()
        && marks.clone().count() >= 2 && marks.all(|byte| byte == first)
    {
        return Kind::Rule;
    }
    Kind::Prose
}

/// How a line of a list, or of a quote, starts: where in the line its indentation, its mark and its
/// text do.
struct Item {
    indent: usize,
    mark: usize,
    /// After the mark and the spaces that follow it, the box of a task included.
    text: usize,
    /// What a line that goes on with it starts with, after the same quotes and indentation.
    next: String,
    /// Where the `x` or the space of its box is.
    task: Option<usize>,
}

fn item(line: &str) -> Option<Item> {
    let bytes = line.as_bytes();
    let mut indent = 0;
    // The quotes that it is in, each with the space after it.
    while let Some(quote) = line[indent..].find(|c| !matches!(c, ' ' | '\t')).map(|at| indent + at)
        && bytes[quote] == b'>'
    {
        indent = quote + 1 + usize::from(bytes.get(quote + 1) == Some(&b' '));
    }
    let mark = indent + line[indent..].bytes().take_while(|byte| matches!(byte, b' ' | b'\t')).count();
    let digits = line[mark..].bytes().take_while(u8::is_ascii_digit).count();
    let (after, next) = match bytes.get(mark + digits) {
        Some(&bullet @ (b'-' | b'*' | b'+')) if digits == 0 => (mark + 1, String::from(char::from(bullet))),
        Some(&end @ (b'.' | b')')) if (1..=9).contains(&digits) => {
            let number: u32 = line[mark..mark + digits].parse().ok()?;
            (mark + digits + 1, format!("{}{}", number + 1, char::from(end)))
        }
        _ if indent > 0 => return Some(Item { indent, mark: indent, text: indent, next: String::new(), task: None }),
        _ => return None,
    };
    let gap = line[after..].bytes().take_while(|byte| matches!(byte, b' ' | b'\t')).count();
    if gap == 0 && after < line.len() {
        return None;
    }
    let mut item = Item { indent, mark, text: after + gap, next: next + " ", task: None };
    if let Some(rest) = line[item.text..].strip_prefix('[')
        && matches!(rest.as_bytes(), [b' ' | b'x' | b'X', b']'] | [b' ' | b'x' | b'X', b']', b' ' | b'\t', ..])
    {
        item.task = Some(item.text + 1);
        item.text = (item.text + 4).min(line.len());
        item.next += "[ ] ";
    }
    Some(item)
}

pub(super) fn line_at(text: &str, at: usize) -> Range<usize> {
    let start = text[..at].rfind('\n').map_or(0, |at| at + 1);
    let end = text[at..].find('\n').map_or(text.len(), |end| at + end);
    start..if text[start..end].ends_with('\r') { end - 1 } else { end }
}

/// Whether the line that starts at `start` is in a block of code.
fn in_code(text: &str, start: usize) -> bool {
    let mut fence = None;
    for line in text[..start].lines() {
        kind(line, &mut fence);
    }
    fence.is_some()
}

/// What Enter at `at` types, and what it goes over: the start of the next item in a list or a quote,
/// and the end of either in a line that has nothing else.
pub(super) fn enter(text: &str, at: usize) -> (Range<usize>, String) {
    let line = line_at(text, at);
    let (written, column) = (&text[line.clone()], at - line.start);
    let blank = written.len() - written.trim_start_matches([' ', '\t']).len();
    let code = in_code(text, line.start);
    if let Some(item) = item(written).filter(|item| !code && column >= item.text) {
        if written[item.text..].trim().is_empty() {
            // A quote around the list goes on.
            let kept = if item.mark == item.indent && item.next.is_empty() { 0 } else { item.indent };
            return (line.start + kept..line.end, String::new());
        }
        return (at..at, format!("\n{}{}", &written[..item.mark], item.next));
    }
    (at..at, format!("\n{}", &written[..blank.min(column)]))
}

/// What Tab, or with `back` Shift+Tab, makes of the lines that `selection` touches: the bytes that it
/// changes, what goes there, and where the selection is then. None where it changes nothing.
pub(super) fn indent(text: &str, selection: Range<usize>, back: bool) -> Option<(Range<usize>, String, Range<usize>)> {
    let first = line_at(text, selection.start);
    let code = in_code(text, first.start);
    let own = item(&text[first.clone()]).filter(|item| !code && !item.next.is_empty());
    if selection.is_empty() && own.is_none() && !back {
        let column = text[first.start..selection.start].chars().count();
        let spaces = if code { 4 - column % 4 } else { 2 };
        let at = selection.start + spaces;
        return Some((selection, " ".repeat(spaces), at..at));
    }
    // An item goes in under the text of the one above it, which starts after its mark.
    let step = own.map_or(if code { 4 } else { 2 }, |item| item.next.split(' ').next().unwrap().len() + 1);
    let mut end = selection.end;
    if !selection.is_empty() && text[..end].ends_with('\n') {
        end -= 1;
    }
    let range = first.start..line_at(text, end).end;
    let mut new = String::with_capacity(range.len() + step);
    let mut moved = [selection.start, selection.end];
    let mut start = range.start;
    for (index, line) in text[range.clone()].split('\n').enumerate() {
        if index > 0 {
            new.push('\n');
        }
        let quotes = item(line).filter(|_| !code).map_or(0, |item| item.indent);
        let gone = if !back { 0 } else if line[quotes..].starts_with('\t') { 1 } else {
            line[quotes..].bytes().take(step).take_while(|&byte| byte == b' ').count()
        };
        let come = if back || line.trim().is_empty() && !selection.is_empty() { 0 } else { step };
        let at = start + quotes;
        for (end, was) in moved.iter_mut().zip([selection.start, selection.end]) {
            // What is selected from a line's start stays so.
            if was > at || was == at && (selection.is_empty() || was == selection.end) {
                *end = *end + come - gone.min(was - at);
            }
        }
        new.push_str(&line[..quotes]);
        new.extend(std::iter::repeat_n(' ', come));
        new.push_str(&line[quotes + gone..]);
        start += line.len() + 1;
    }
    (new != text[range.clone()]).then_some((range, new, moved[0]..moved[1]))
}

/// Where the mark in the box of the task is whose text starts at, or whose line holds, `at`, and
/// what a click makes of it.
pub(super) fn tick(text: &str, at: usize) -> Option<(Range<usize>, &'static str)> {
    let line = line_at(text, at);
    let mark = line.start + item(&text[line.clone()])?.task?;
    Some((mark..mark + 1, if text.as_bytes()[mark] == b' ' { "x" } else { " " }))
}

/// Where the marks of a line of a list or a quote end, and its text begins.
pub(super) fn marks(line: &str) -> usize {
    item(line).map_or(0, |item| item.text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_input::{Edit, LINES, To, Waiting};

    /// `text` with the caret at `|`, and what Enter there makes of it.
    fn entered(text: &str) -> String {
        let at = text.find('|').unwrap();
        let text = text.replace('|', "");
        let (range, new) = enter(&text, at);
        format!("{}{new}|{}", &text[..range.start], &text[range.end..])
    }

    /// `text`, whose selection is between two `|`, or at one, after Tab or Shift+Tab.
    fn tabbed(text: &str, back: bool) -> String {
        let start = text.find('|').unwrap();
        let end = text[start + 1..].find('|').map_or(start, |end| start + end);
        let text = text.replace('|', "");
        let Some((range, new, now)) = indent(&text, start..end, back) else { return "same".into() };
        let mut text = format!("{}{new}{}", &text[..range.start], &text[range.end..]);
        text.insert(now.end, '|');
        if !now.is_empty() {
            text.insert(now.start, '|');
        }
        text
    }

    #[test]
    fn enter_goes_on_with_a_list_and_ends_it_in_an_empty_item() {
        for (from, to) in [
            ("- a|", "- a\n- |"),
            ("- a|b", "- a\n- |b"),
            ("  * a|", "  * a\n  * |"),
            ("9. a|", "9. a\n10. |"),
            ("1) a|", "1) a\n2) |"),
            ("- [x] done|", "- [x] done\n- [ ] |"),
            ("> said|", "> said\n> |"),
            ("> - a|", "> - a\n> - |"),
            ("- a\n- |", "- a\n|"),
            ("- a\n  - [ ] |", "- a\n|"),
            ("> - a\n> - |", "> - a\n> |"),
            ("> a\n> |", "> a\n|"),
            ("|- a", "\n|- a"),
            ("- a\r\n- b|\r\n", "- a\r\n- b\n- |\r\n"),
            ("prose|", "prose\n|"),
            ("-dash|", "-dash\n|"),
            ("---|", "---\n|"),
            ("```\n- a|", "```\n- a\n|"),
            ("```\n    a|", "```\n    a\n    |"),
            ("- a\n  more|", "- a\n  more\n  |"),
        ] {
            assert_eq!(entered(from), to, "{from:?}");
        }
    }

    #[test]
    fn tab_moves_items_in_and_out_with_the_selection_on_the_same_text() {
        for (from, back, to) in [
            ("- a|", false, "  - a|"),
            ("1. a|", false, "   1. a|"),
            ("- [ ] a|b", false, "  - [ ] a|b"),
            ("  - a|", true, "- a|"),
            (" - a|", true, "- a|"),
            ("\t- a|", true, "- a|"),
            ("- a|", true, "same"),
            ("> - a|", false, ">   - a|"),
            ("|- a\n- b|\n- c", false, "|  - a\n  - b|\n- c"),
            ("|- a\n|- b", false, "|  - a\n|- b"),
            ("|  - a\n  - b|", true, "|- a\n- b|"),
            ("word|", false, "word  |"),
            ("```\nab|", false, "```\nab  |"),
            ("```\n|a\n\nb|", false, "```\n|    a\n\n    b|"),
        ] {
            assert_eq!(tabbed(from, back), to, "{from:?} {back}");
        }
    }

    #[test]
    fn a_click_ticks_only_a_task() {
        let ticked = |text: &str| tick(text, text.len()).map(|(at, new)| format!("{}{new}{}", &text[..at.start], &text[at.end..]));
        assert_eq!(ticked("a\n- [ ] b").as_deref(), Some("a\n- [x] b"));
        assert_eq!(ticked("  2. [X] b").as_deref(), Some("  2. [ ] b"));
        assert_eq!(ticked("- [ ]").as_deref(), Some("- [x]"));
        assert_eq!(ticked("- [ ](link)"), None);
        assert_eq!(ticked("[ ] b"), None);
    }

    #[test]
    fn code_is_what_is_between_its_fences_and_a_long_line_is_laid_out_in_parts() {
        let kinds = |text: &str| parts(text, true).into_iter().map(|part| part.kind).collect::<Vec<_>>();
        assert_eq!(kinds("# a\n```rs\n# b\n~~~\n```\n- - -\n|a|\n#b"), [
            Kind::Heading(1), Kind::Fence, Kind::Code, Kind::Code, Kind::Fence, Kind::Rule, Kind::Table, Kind::Prose,
        ]);
        assert_eq!(kinds(""), [Kind::Prose]);
        let long = format!("{}\r\nend\n", "word ".repeat(PART / 2));
        let parts = parts(&long, true);
        assert!(parts.iter().all(|part| part.at.len() <= PART));
        assert_eq!(parts.iter().map(|part| &long[part.at.clone()]).collect::<String>(), long.replace(['\r', '\n'], ""));
        assert_eq!(parts.last().unwrap().at, long.len()..long.len());
    }

    #[test]
    fn undo_goes_back_a_word_at_a_time_and_a_replacement_whole() {
        let mut text = Text::new("one".into(), LINES, 100);
        let mut waiting = Waiting::<Text>::default();
        for typed in [" ", "t", "w", "o", " ", "x"] {
            waiting.type_text(&mut text, None, typed);
        }
        waiting.edit(&mut text, Edit::Erase(To::Left));
        waiting.edit(&mut text, Edit::Erase(To::WordLeft));
        waiting.edit(&mut text, Edit::All);
        waiting.type_text(&mut text, None, "new");
        assert_eq!(text.text(), "new");
        let mut seen = Vec::new();
        while text.step(false) {
            seen.push(text.text().to_owned());
        }
        assert_eq!(seen, ["one ", "one two ", "one two x", "one two ", "one ", "one"]);
        while text.step(true) {}
        assert_eq!((text.text(), text.input.caret()), ("new", 3));
        // Typing after an undo starts anew: what was taken back is gone.
        text.step(false);
        waiting.type_text(&mut text, None, "!");
        assert!(!text.step(true));
        text.step(false);
        assert_eq!(text.text(), "one ");
    }

    #[test]
    fn undo_takes_back_a_paste_that_landed_late_as_its_own_step() {
        let mut text = Text::new("a".into(), LINES, 100);
        let mut waiting = Waiting::<Text>::default();
        let paste = waiting.paste(&mut text);
        waiting.type_text(&mut text, None, "!");
        waiting.came(&mut text, paste, Some("long".into()), &mut []);
        assert_eq!(text.text(), "along!");
        assert!(text.step(false));
        assert!(text.step(false));
        assert_eq!(text.text(), "a");
    }

    #[test]
    fn a_change_by_someone_else_leaves_the_caret_in_its_word() {
        let mut text = Text::new("- [ ] ship it".into(), LINES, 100);
        text.input.select(8..8);
        text.follow("- [x] ship it\n- [ ] rest");
        assert_eq!((text.text(), text.input.caret()), ("- [x] ship it\n- [ ] rest", 8));
    }
}
