use super::screen::row_text;
use std::sync::Arc;
use vt100::Screen;

/// What a program prints for a row of a kitty graphics image, instead of text.
const IMAGE_CELL: char = '\u{10EEEE}';

/// The end of a terminal's text, scrollback and screen, as `agent.read` gives it: soft-wrapped rows
/// joined, blanks trimmed off each line's end, and none of the blank rows below the last output.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tail {
    pub(crate) lines: Vec<String>,
    /// It starts at the first line the terminal ever printed, so two reads count lines alike.
    whole: bool,
    /// How many rows the screen has: at most so many of the last lines can still change.
    height: usize,
    /// The row that the cursor is in.
    pub(crate) row: String,
    /// The program has the whole screen, which shows what was there before once it ends.
    pub(crate) alternate: bool,
}

impl Tail {
    /// The last `limit` lines. The screen's scroll position is as it was once this returns.
    /// `history` is how many rows of scrollback the terminal keeps at most.
    pub(super) fn read(screen: &mut Screen, limit: usize, history: usize) -> Self {
        let scrolled = screen.scrollback();
        screen.set_scrollback(0);
        let row = screen.cursor_position().0;
        let row = row_text((0..screen.size().1).map_while(|col| screen.cell(row, col)));
        let alternate = screen.alternate_screen();
        screen.set_scrollback(usize::MAX);
        let above = screen.scrollback();
        let (height, cols) = screen.size();
        // From the bottom, a screen at a time: each row's text, and whether it goes on in the next.
        let mut rows: Vec<(String, bool)> = Vec::new();
        let mut lines = 0;
        let mut top = above + usize::from(height);
        // One line more than asked, whose start may be out of reach, and which is then left out.
        while top > 0 && lines <= limit {
            let offset = (above + usize::from(height)).saturating_sub(top).min(above);
            screen.set_scrollback(offset);
            let first = above - offset;
            let shown: Vec<_> = screen.rows(0, cols).take(top - first).collect();
            for (row, text) in shown.into_iter().enumerate().rev() {
                let wrapped = screen.row_wrapped(row as u16);
                if rows.is_empty() && !wrapped && text.trim_end().is_empty() {
                    continue;
                }
                lines += usize::from(!wrapped || rows.is_empty());
                rows.push((text, wrapped));
            }
            top = first;
        }
        screen.set_scrollback(scrolled);

        let whole = top == 0 && lines <= limit;
        let mut out: Vec<String> = Vec::with_capacity(lines.min(limit) + 1);
        let mut open = false;
        for (text, wrapped) in rows.into_iter().rev() {
            if open {
                out.last_mut().expect("an open line").push_str(&text);
            } else {
                out.push(text);
            }
            open = wrapped;
        }
        for line in &mut out {
            line.truncate(line.trim_end().len());
        }
        let image = |line: &String| line.contains(IMAGE_CELL);
        out.dedup_by(|next, line| image(next) && image(line));
        for line in out.iter_mut().filter(|line| image(line)) {
            *line = "[image]".into();
        }
        let extra = out.len().saturating_sub(limit);
        out.drain(..extra);
        Self { lines: out, whole: whole && above < history, height: height.into(), row, alternate }
    }

    /// Where in `self` the output starts that came after `before`, an earlier read of the same
    /// terminal: the first line that reads differently now, such as a prompt that got its command
    /// or an input box that a reply replaced. None if `before` is no longer in reach, or that is
    /// not sure. `same`: both came from one attachment, whose lines do not move.
    pub(crate) fn since(&self, before: &Self, same: bool) -> Option<usize> {
        let shared = |start: usize| {
            self.lines[start..].iter().zip(&before.lines).take_while(|(now, then)| now == then).count()
        };
        if self.whole && (before.lines.is_empty() || same && before.whole) {
            return Some(shared(0));
        }
        // Its first line is the terminal's, which is out of reach.
        if before.whole && !self.whole {
            return None;
        }
        let mut best = (0, None);
        for start in 0..self.lines.len() {
            let count = shared(start);
            if count > best.0 {
                best = (count, Some(start + count));
            } else if count == best.0 {
                best.1 = None;
            }
        }
        // The lines above the screen stay as they are, so a place without all of them is another one.
        let above = before.lines.len().saturating_sub(before.height);
        // What was typed has changed the last lines of `before`. So on another attachment, a place
        // that has all of them, or that nothing follows, is a later copy, such as the next prompt.
        let copy = |start: usize| best.0 == before.lines.len() || start == self.lines.len();
        best.1.filter(|&start| best.0 >= above && (same || !copy(start)))
    }
}

pub(crate) type TailRequest = (usize, smol::channel::Sender<Arc<Tail>>);

#[cfg(test)]
mod tests {
    use super::*;
    use vt100::Parser;

    fn tail(parser: &mut Parser, limit: usize) -> Tail {
        Tail::read(parser.screen_mut(), limit, 100)
    }

    fn lines(tail: &Tail) -> Vec<&str> {
        tail.lines.iter().map(String::as_str).collect()
    }

    #[test]
    fn reads_scrollback_and_screen_as_whole_lines_and_leaves_the_scroll_position() {
        let mut parser = Parser::new(3, 5, 100);
        parser.process(b"one\r\nabcdefghijkl\r\n\r\nfour\r\nfive");
        parser.screen_mut().set_scrollback(2);
        assert_eq!(lines(&tail(&mut parser, 100)), ["one", "abcdefghijkl", "", "four", "five"]);
        assert_eq!(lines(&tail(&mut parser, 4)), ["abcdefghijkl", "", "four", "five"]);
        assert_eq!(lines(&tail(&mut parser, 1)), ["five"]);
        assert_eq!(parser.screen().scrollback(), 2);
    }

    #[test]
    fn a_cleared_screen_has_no_lines() {
        assert!(tail(&mut Parser::new(4, 10, 100), 10).lines.is_empty());
    }

    #[test]
    fn a_reply_starts_at_the_line_that_took_the_prompt() {
        let mut parser = Parser::new(4, 20, 100);
        parser.process(b"$ ");
        let before = tail(&mut parser, 400);
        parser.process(b"echo hi\r\nhi\r\n$ ");
        let now = tail(&mut parser, 2000);
        assert_eq!(lines(&now)[now.since(&before, true).unwrap()..], ["$ echo hi", "hi", "$"]);
    }

    #[test]
    fn another_attachment_finds_the_place_by_what_it_said_or_owns_up() {
        let before = read(&["build ok", "> type here"]);
        let now = read(&["older", "build ok", "> fix it", "done"]);
        assert_eq!(now.since(&before, false), Some(2));
        let twice = read(&["build ok", "> a", "build ok", "> b"]);
        assert_eq!(twice.since(&before, false), None);
        assert_eq!(read(&["all", "gone"]).since(&before, false), None);
    }

    /// The end of a longer text, on a screen of 24 rows.
    fn read(text: &[&str]) -> Tail {
        Tail { lines: text.iter().map(|line| (*line).to_owned()).collect(), height: 24, ..Tail::default() }
    }

    #[test]
    fn a_later_copy_of_the_line_that_took_the_prompt_is_not_its_place() {
        let shell = Tail { whole: true, ..read(&["$ make", "done", "$"]) };
        assert_eq!(shell.since(&Tail { whole: true, ..read(&["$"]) }, false), None);
        let before = read(&["~/repo", "$"]);
        assert_eq!(read(&["~/repo", "$ make", "done", "~/repo", "$"]).since(&before, false), None);
        assert_eq!(before.since(&before, false), None, "whether the prompt came at all is not known");
        assert_eq!(before.since(&before, true), Some(2), "nothing came yet");
    }

    #[test]
    fn a_reply_that_pushed_its_prompt_out_of_reach_has_no_start() {
        let now = read(&["done", "~/repo", "$ ls", "file"]);
        assert_eq!(now.since(&Tail { whole: true, ..read(&["~/repo", "$"]) }, true), None);
        assert_eq!(now.since(&Tail { whole: true, ..Tail::default() }, true), None);
        let long = Tail { height: 2, ..read(&["~/repo", "$ make", "done", "~/repo", "$"]) };
        assert_eq!(now.since(&long, true), None, "only the first of its lines above the screen stand there");
    }
}
