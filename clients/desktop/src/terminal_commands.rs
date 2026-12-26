use super::screen::row_text;
use std::{collections::VecDeque, time::{Duration, Instant}};
use vt100::Screen;

/// How many finished commands a terminal remembers.
pub(crate) const REMEMBERED: usize = 200;
/// How many programs may run in each other with marks of their own.
const DEPTH: usize = 8;

/// A command that a terminal's shell ran.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Command {
    /// Its first line. None: it had scrolled away as it started.
    pub(crate) line: Option<String>,
    /// How many lines it has.
    lines: usize,
    pub(crate) exit: Option<i32>,
    pub(crate) took: Duration,
}

impl Command {
    pub(super) fn short_name(&self) -> Option<String> {
        let name = self.line.as_deref()?;
        let mut chars = name.chars();
        let mut short: String = chars.by_ref().take(60).collect();
        if chars.next().is_some() { short.push('…'); }
        Some(short)
    }

    pub(super) fn notice(&self) -> String {
        let name = self.short_name().unwrap_or_else(|| "Command".into());
        let outcome = self.exit.filter(|&code| code != 0).map_or_else(|| "finished".into(), |code| format!("exited {code}"));
        format!("{name} {outcome} · {} s", self.took.as_secs())
    }
}

struct Running {
    /// None: of a program that marks what it does as a shell would, but shows no prompt.
    command: Option<Command>,
    since: Instant,
}

/// What a terminal's shell ran since the app attached to it, by the marks of its integration
/// (OSC 133): A where a prompt begins, B where what is typed there does, C where the output begins,
/// and D once the command has ended.
#[derive(Default)]
pub(super) struct Commands {
    /// The row that the prompt began in, from the first that the terminal keeps.
    prompt: Option<usize>,
    /// How many lines a prompt has above the one that takes the command.
    above: usize,
    /// What stands before the command on its row.
    input: Option<String>,
    running: Vec<Running>,
    finished: VecDeque<Command>,
}

/// Why there is no output to give.
#[derive(Debug, PartialEq)]
pub(crate) enum NoBlock {
    /// There are only so many commands.
    Unknown(usize),
    /// The rows of the command are gone.
    Gone(Option<String>),
}

pub(crate) type BlockRequest = (usize, smol::channel::Sender<Result<(Command, Vec<String>), NoBlock>>);

fn row(screen: &Screen, row: u16, cols: u16) -> String {
    row_text((0..cols).map_while(|col| screen.cell(row, col)))
}

/// The row that the cursor is in, from the first that the terminal keeps. None once it drops rows.
fn place(screen: &mut Screen, history: usize) -> Option<usize> {
    screen.set_scrollback(usize::MAX);
    let above = screen.scrollback();
    screen.set_scrollback(0);
    (above < history).then(|| above + usize::from(screen.cursor_position().0))
}

/// Whether `line` is where `command` was typed: after a prompt, or alone.
fn holds(line: &str, command: &str) -> bool {
    line.trim_end().strip_suffix(command).is_some_and(|prompt| prompt.is_empty() || prompt.ends_with(char::is_whitespace))
}

impl Commands {
    pub(super) fn last(&self) -> Option<&Command> { self.finished.back() }

    pub(super) fn at_prompt(&self) -> bool { self.running.is_empty() }

    pub(super) fn mark(&mut self, screen: &mut Screen, mark: &[u8], params: &[&[u8]], history: usize) -> bool {
        // The cursor is on the screen itself, wherever the user has scrolled to.
        let scrolled = screen.scrollback();
        screen.set_scrollback(0);
        let finished = self.note(screen, mark, params, history);
        screen.set_scrollback(scrolled);
        finished
    }

    fn note(&mut self, screen: &mut Screen, mark: &[u8], params: &[&[u8]], history: usize) -> bool {
        match mark {
            b"A" => self.prompt = place(screen, history),
            b"B" => {
                let (from, to) = (self.prompt.take(), place(screen, history));
                let (at, col) = screen.cursor_position();
                if let (Some(from), Some(to)) = (from, to) {
                    self.above = (0..at).rev().take(to.saturating_sub(from)).filter(|&row| !screen.row_wrapped(row)).count();
                }
                self.input = Some(row(screen, at, col));
            }
            b"C" if self.running.len() < DEPTH => {
                let command = self.input.take().map(|prompt| Self::typed(screen, &prompt));
                self.running.push(Running { command, since: Instant::now() });
            }
            b"D" => {
                if let Some(Running { command: Some(command), since }) = self.running.pop() {
                    if self.finished.len() == REMEMBERED {
                        self.finished.pop_front();
                    }
                    let exit = params.first().and_then(|exit| std::str::from_utf8(exit).ok()?.parse().ok());
                    self.finished.push_back(Command { exit, took: since.elapsed(), ..command });
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    /// What stands above the cursor since the last row that starts with `prompt`.
    fn typed(screen: &Screen, prompt: &str) -> Command {
        let (cursor, _) = screen.cursor_position();
        let (_, cols) = screen.size();
        let mut line = None;
        let mut lines = 0;
        for at in (0..cursor).rev() {
            let goes_on = screen.row_wrapped(at);
            let text = row(screen, at, cols);
            lines += usize::from(!goes_on);
            if let Some(typed) = text.strip_prefix(prompt) && (at == 0 || !screen.row_wrapped(at - 1)) {
                let mut typed = typed.to_owned();
                for next in at..cursor {
                    if !screen.row_wrapped(next) {
                        break;
                    }
                    typed.push_str(&row(screen, next + 1, cols));
                }
                line = Some(typed.trim().to_owned()).filter(|line| !line.is_empty());
                break;
            }
        }
        Command { line, lines: lines.max(1), exit: None, took: Duration::ZERO }
    }

    /// The command that is `back` from the last one, which is 0, and its output: the lines of `text`,
    /// all that the terminal has, from where it was typed to the next prompt.
    pub(super) fn block(&self, back: usize, text: &[String]) -> Result<(Command, Vec<String>), NoBlock> {
        let count = self.finished.len();
        let command = count.checked_sub(back + 1).map(|at| &self.finished[at]).ok_or(NoBlock::Unknown(count))?;
        let gone = || NoBlock::Gone(command.line.clone());
        let find = |command: &Command, before: usize| {
            let line = command.line.as_deref()?;
            text[..before].iter().rposition(|text| holds(text, line))
        };
        // Without a command that runs, the last line is the prompt that waits for one.
        let mut next = match self.running.first() {
            Some(Running { command: Some(running), .. }) => find(running, text.len()).ok_or_else(gone)?,
            _ => text.len().saturating_sub(1),
        };
        for newer in self.finished.range(count - back..).rev() {
            next = find(newer, next).ok_or_else(gone)?;
        }
        let from = match find(command, next) {
            Some(line) => line + command.lines,
            // It has cleared the screen that it was typed on.
            None if command.line.as_deref().is_some_and(|line| {
                line.split([' ', ';', '&', '|']).any(|word| matches!(word, "clear" | "reset"))
            }) => 0,
            None => return Err(gone()),
        };
        let to = next.saturating_sub(self.above).max(from).min(text.len());
        Ok((command.clone(), text[from.min(to)..to].to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::vt::Emulator;

    fn terminal(rows: u16, cols: u16) -> Emulator {
        Emulator::new(rows, cols, 100, super::super::input_channel().0)
    }

    /// What a shell prints for `command` with a prompt of two rows, and then its next prompt.
    fn ran(command: &str, output: &str, exit: i32) -> String {
        format!("{}\r\n\x1b]133;C\x07{output}\x1b]133;D;{exit}\x07{PROMPT}", command.replace('\n', "\r\n> "))
    }

    const PROMPT: &str = "\x1b]133;A\x07~/src main\r\n$ \x1b]133;B\x07";

    fn read(terminal: &mut Emulator, back: usize) -> Result<(String, Option<i32>, Vec<String>), NoBlock> {
        terminal.block(back).map(|(command, lines)| (command.line.unwrap(), command.exit, lines))
    }

    #[test]
    fn each_finished_command_has_its_own_output_though_the_screen_has_scrolled() {
        let mut terminal = terminal(6, 20);
        terminal.process(PROMPT.as_bytes());
        assert_eq!(read(&mut terminal, 0), Err(NoBlock::Unknown(0)));
        for bytes in [
            ran("make", "one\r\ntwo\r\n", 0),
            ran("make", "three\r\n", 2),
            ran("for x in 1; do\necho $x\ndone", "1\r\n", 0),
            ran("echo a command that wraps on its row", "wide\r\n", 0),
            ran("true", "", 0),
        ] {
            terminal.process(bytes.as_bytes());
        }
        let lines = |lines: &[&str]| lines.iter().map(|&line| line.to_owned()).collect::<Vec<_>>();
        assert_eq!(read(&mut terminal, 0), Ok(("true".into(), Some(0), vec![])));
        assert_eq!(read(&mut terminal, 1), Ok(("echo a command that wraps on its row".into(), Some(0), lines(&["wide"]))));
        assert_eq!(read(&mut terminal, 2), Ok(("for x in 1; do".into(), Some(0), lines(&["1"]))));
        assert_eq!(read(&mut terminal, 3), Ok(("make".into(), Some(2), lines(&["three"]))));
        assert_eq!(read(&mut terminal, 4), Ok(("make".into(), Some(0), lines(&["one", "two"]))));
        assert_eq!(read(&mut terminal, 5), Err(NoBlock::Unknown(5)));
    }

    #[test]
    fn a_prompt_that_wraps_is_no_output_also_while_the_user_looks_further_up() {
        let mut terminal = terminal(4, 20);
        let prompt = PROMPT.replace("~/src main", "~/a/way/down/the/tree/src main");
        terminal.process(prompt.as_bytes());
        terminal.process(ran("make", "one\r\ntwo\r\n", 0).replace(PROMPT, &prompt).as_bytes());
        assert_eq!(read(&mut terminal, 0), Ok(("make".into(), Some(0), vec!["one".to_owned(), "two".to_owned()])));
        terminal.screen_mut().set_scrollback(2);
        terminal.process(ran("test", "three\r\n", 0).replace(PROMPT, &prompt).as_bytes());
        assert_eq!(read(&mut terminal, 0), Ok(("test".into(), Some(0), vec!["three".to_owned()])));
    }

    #[test]
    fn a_program_that_runs_is_no_output_of_the_command_before_it_and_its_own_marks_are_no_commands() {
        let mut terminal = terminal(8, 40);
        terminal.process(PROMPT.as_bytes());
        terminal.process(ran("make", "done\r\n", 0).as_bytes());
        terminal.process(b"agent\r\n\x1b]133;C\x07busy\r\n\x1b]133;C\x07\x1b]133;D;1\x07");
        assert_eq!(read(&mut terminal, 0), Ok(("make".into(), Some(0), vec!["done".to_owned()])));
        terminal.process(b"\x1b]133;D;130\x07");
        terminal.process(PROMPT.as_bytes());
        assert_eq!(read(&mut terminal, 0), Ok(("agent".into(), Some(130), vec!["busy".to_owned()])));
        terminal.process(b"clear\r\n\x1b]133;C\x07\x1b[H\x1b[2J\x1b[3J\x1b]133;D;0\x07");
        terminal.process(PROMPT.as_bytes());
        assert_eq!(read(&mut terminal, 0), Ok(("clear".into(), Some(0), vec![])));
        assert_eq!(read(&mut terminal, 1), Err(NoBlock::Gone(Some("agent".into()))));
    }
}
