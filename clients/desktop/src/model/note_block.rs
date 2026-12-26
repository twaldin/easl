//! The block of a note's Markdown that a line is in, as the host finds it for a mention: the innermost list
//! item with what is nested in it, a quote, a fence, a row of a table, a paragraph, or a heading with its
//! section.

use super::{Blocks, Container, FenceLine, NoteKind, lines, plain};
use std::ops::{Range, RangeInclusive};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteBlock {
    Paragraph,
    Item,
    Heading,
    Quote,
    Code,
    Row,
}

/// A block and what it is under. Lines count from 1.
#[derive(Debug, PartialEq, Eq)]
pub struct NotePlace {
    pub block: NoteBlock,
    pub lines: RangeInclusive<usize>,
    /// The lines of the headings of the sections it is in, outermost first.
    pub headings: Vec<RangeInclusive<usize>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Leaf {
    /// A blank line or a rule.
    None,
    Prose,
    Heading(u8),
    Fence,
    Indented,
}

struct Line {
    /// Its bytes in the Markdown.
    at: Range<usize>,
    leaf: Leaf,
    /// The first line of its paragraph, code or heading.
    first: usize,
    /// The containers it is in, outermost first: whether each is a list item, and its first line.
    around: Vec<(bool, usize)>,
    blank: bool,
    /// It and the line under it start a table.
    heads: bool,
}

/// The lines of a note's Markdown and their blocks, read once for all that is asked of them.
pub struct NoteLines(Vec<Line>);

fn read(markdown: &str, heads_table: impl Fn(&str, &str) -> bool) -> Vec<Line> {
    let mut blocks = Blocks::default();
    let mut read: Vec<Line> = Vec::new();
    // The last line that is not blank, and what the line above says.
    let (mut filled, mut above) = (None, "");
    for (index, source) in lines(markdown).enumerate() {
        let number = index + 1;
        blocks.number = number;
        let (fenced, paragraph) = (blocks.fence.is_some(), blocks.paragraph);
        let shown = plain(source, &mut blocks);
        let around: Vec<_> = blocks.containers.iter().zip(&blocks.starts)
            .map(|(container, start)| (matches!(container, Container::Item(_)), *start)).collect();
        // Indented code goes on after blank lines.
        let last = filled.map(|index: usize| &read[index]);
        let goes_on = |leaf| last.filter(|last| last.leaf == leaf && last.around == around).map(|last| last.first);
        let opens = shown.as_ref().is_some_and(|line| matches!(line.fence, Some(FenceLine::Open(_))));
        let inside = fenced && !opens && match &shown {
            Some(line) => line.kind == NoteKind::Code && (blocks.fence.is_some() || line.fence.is_some()),
            None => blocks.fence.is_none(),
        };
        let (leaf, first) = if inside {
            (Leaf::Fence, read.last().map_or(number, |last| last.first))
        } else {
            match shown.as_ref().map(|line| line.kind) {
                _ if opens => (Leaf::Fence, number),
                None => (Leaf::Fence, number),
                Some(NoteKind::Prose) => {
                    let first = goes_on(Leaf::Prose).filter(|_| paragraph);
                    (Leaf::Prose, first.unwrap_or(number))
                }
                Some(NoteKind::Heading(level)) => (Leaf::Heading(level), number),
                Some(NoteKind::Underline(level)) => {
                    let first = goes_on(Leaf::Prose).unwrap_or(number);
                    for line in &mut read[first - 1..] {
                        line.leaf = Leaf::Heading(level);
                    }
                    (Leaf::Heading(level), first)
                }
                Some(NoteKind::Code) => (Leaf::Indented, goes_on(Leaf::Indented).unwrap_or(number)),
                Some(NoteKind::Rule | NoteKind::Blank) => (Leaf::None, number),
            }
        };
        // A line of a quote that has no more than the quote's mark is blank too.
        let blank = source.trim().is_empty() || shown.as_ref().is_some_and(|line| line.kind == NoteKind::Blank);
        let text = shown.map_or("", |line| line.text);
        if leaf == Leaf::Prose && first < number {
            read[index - 1].heads = heads_table(above, text);
        }
        if !blank {
            filled = Some(index);
        }
        above = text;
        let start = source.as_ptr() as usize - markdown.as_ptr() as usize;
        read.push(Line { at: start..start + source.len(), leaf, first, around, blank, heads: false });
    }
    read
}

impl NoteLines {
    /// `heads_table` says whether a line of text and the one under it start a table.
    pub fn new(markdown: &str, heads_table: impl Fn(&str, &str) -> bool) -> Self {
        Self(read(markdown, heads_table))
    }

    /// The line that has the byte `at` of the Markdown.
    pub fn holding(&self, at: usize) -> usize {
        self.0.partition_point(|line| line.at.start <= at)
    }

    /// The byte that `line` starts at.
    pub fn start(&self, line: usize) -> Option<usize> {
        Some(self.0.get(line.checked_sub(1)?)?.at.start)
    }

    /// What `lines` of `markdown`, which these are of, say.
    pub fn text<'a>(&self, markdown: &'a str, lines: &RangeInclusive<usize>) -> impl Iterator<Item = &'a str> + Clone {
        self.0[lines.start() - 1..*lines.end()].iter().map(|line| &markdown[line.at.clone()])
    }

    /// The block that holds `line`, or None for a blank line, a rule, and one past the end.
    pub fn place(&self, line: usize) -> Option<NotePlace> {
        let read = &self.0;
        let at = read.get(line.checked_sub(1)?)?;
        // The last line for which all from `line` on are in the block.
        let last = |holds: &dyn Fn(&Line) -> bool| line + read[line..].iter().take_while(|line| holds(line)).count();
        let leaf_end = || last(&|other| (other.leaf, other.first) == (at.leaf, at.first) || at.leaf == Leaf::Indented && other.blank);
        let held = |depth: usize| {
            let container = at.around[depth];
            (container.1, last(&|other| other.around.get(depth) == Some(&container)))
        };
        let table = || Some(at.first + read[at.first - 1..leaf_end()].iter().position(|line| line.heads)?);
        let (block, first, end) = match at.leaf {
            Leaf::Fence | Leaf::Indented => (NoteBlock::Code, at.first, leaf_end()),
            Leaf::Prose if let Some(head) = table().filter(|head| *head <= line) => {
                // The line under a table's head is no row of its own.
                let row = if line == head + 1 { head } else { line };
                (NoteBlock::Row, row, row)
            }
            leaf => if let Some(item) = at.around.iter().rposition(|(item, _)| *item) {
                let (first, end) = held(item);
                (NoteBlock::Item, first, end)
            } else if !at.around.is_empty() {
                let (first, end) = held(0);
                (NoteBlock::Quote, first, end)
            } else {
                match leaf {
                    Leaf::Heading(level) => {
                        let next = read[line..].iter().position(|other| {
                            other.around.is_empty() && other.first > at.first && matches!(other.leaf, Leaf::Heading(next) if next <= level)
                        });
                        (NoteBlock::Heading, at.first, next.map_or(read.len(), |next| line + next))
                    }
                    Leaf::Prose => {
                        // The head of a table ends the text over it.
                        let end = table().map_or_else(leaf_end, |head| head - 1);
                        (NoteBlock::Paragraph, at.first, end)
                    }
                    _ => return None,
                }
            },
        };
        // Blank lines after a block are no part of it.
        let end = (first..=end).rev().find(|line| !read[line - 1].blank).filter(|end| line <= *end || block == NoteBlock::Row)?;
        let mut headings: Vec<(u8, RangeInclusive<usize>)> = Vec::new();
        for (index, other) in read[..first - 1].iter().enumerate() {
            if let (Leaf::Heading(level), true) = (other.leaf, other.around.is_empty()) {
                if other.first <= index {
                    let lines = &mut headings.last_mut().expect("its first line").1;
                    *lines = *lines.start()..=index + 1;
                    continue;
                }
                while headings.last().is_some_and(|(above, _)| *above >= level) {
                    headings.pop();
                }
                headings.push((level, index + 1..=index + 1));
            }
        }
        Some(NotePlace { block, lines: first..=end, headings: headings.into_iter().map(|(_, lines)| lines).collect() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(markdown: &str, line: usize) -> Option<(NoteBlock, RangeInclusive<usize>)> {
        let lines = NoteLines::new(markdown, |head, under| head.contains('|') && under.starts_with("| -"));
        lines.place(line).map(|place| (place.block, place.lines))
    }

    #[test]
    fn code_and_what_is_in_a_list_or_a_quote_is_found_whole() {
        use NoteBlock::*;
        let markdown = "- one\n\n  ```sh\n  ls\n\n  ```\n- two\n  goes\non\n\n> - in\n>   quote\n>\n> more\n\n    code\n\n    more\n\nHead\nline\n----\ntext";
        for (line, block, lines) in [
            (1, Item, 1..=6), (4, Code, 3..=6), (6, Code, 3..=6), (9, Item, 7..=9), (12, Item, 11..=12), (14, Quote, 11..=14),
            (16, Code, 16..=18), (20, Heading, 20..=23), (22, Heading, 20..=23), (23, Paragraph, 23..=23),
        ] {
            assert_eq!(place(markdown, line), Some((block, lines)), "line {line}");
        }
        assert_eq!(NoteLines::new(markdown, |_, _| false).place(23).unwrap().headings, vec![20..=22; 1]);
        assert_eq!(place(markdown, 10), None);
        assert_eq!(place("text\n| a |\n| - |\n| b |", 1), Some((Paragraph, 1..=1)));
        assert_eq!(place("text\n| a |\n| - |\n| b |", 3), Some((Row, 2..=2)));
        // A fence that nothing ends goes on to the last line.
        assert_eq!(place("```\na\n\nb\n", 2), Some((Code, 1..=4)));
    }
}
