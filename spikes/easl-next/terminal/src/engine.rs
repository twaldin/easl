use alacritty_terminal::{
    Term,
    event::{Event, EventListener},
    grid::{Dimensions, Scroll},
    term::{Config, TermMode, cell::Flags},
    vte::ansi::{Color, CursorShape, Processor},
};
use anyhow::{Result, bail};
use std::{cell::RefCell, rc::Rc};

pub const FG: u32 = 0xd2e4ed;
pub const BG: u32 = 0x152632;
pub const CELL_W: u16 = 10;
pub const CELL_H: u16 = 19;
pub const HISTORY: usize = 1000;

#[derive(Clone, Copy)]
pub struct GridSize {
    pub cols: u16,
    pub rows: u16,
}

impl Dimensions for GridSize {
    fn columns(&self) -> usize {
        self.cols.into()
    }
    fn screen_lines(&self) -> usize {
        self.rows.into()
    }
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
}

pub struct Run {
    pub row: usize,
    pub col: usize,
    pub text: String,
    pub fg: u32,
}

#[derive(Default)]
pub struct Frame {
    pub runs: Vec<Run>,
    pub cursor: Option<(usize, usize)>,
    pub alt: bool,
    pub bracketed: bool,
}

impl Frame {
    fn put(&mut self, row: usize, col: usize, text: &str, fg: u32) {
        if let Some(last) = self.runs.last_mut()
            && last.row == row
            && last.fg == fg
            && last.text.is_ascii()
            && text.is_ascii()
            && last.col + last.text.len() == col
        {
            last.text.push_str(text);
        } else {
            self.runs.push(Run {
                row,
                col,
                text: text.to_owned(),
                fg,
            });
        }
    }
}

#[derive(Clone, Default)]
pub struct Replies(Rc<RefCell<Vec<Vec<u8>>>>);

impl EventListener for Replies {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(text) = event {
            self.0.borrow_mut().push(text.into_bytes());
        }
    }
}

pub enum Engine {
    Alacritty {
        term: Box<Term<Replies>>,
        parser: Processor,
        replies: Replies,
    },
    #[cfg(feature = "ghostty")]
    Ghostty {
        term: ghostty_vt::Terminal,
        render: ghostty_vt::RenderState,
        rows: ghostty_vt::render::RowIterator,
        cells: ghostty_vt::render::CellIterator,
    },
}

impl Engine {
    pub fn new(name: &str, size: GridSize) -> Result<Self> {
        Ok(match name {
            "alacritty" => {
                let replies = Replies::default();
                let config = Config {
                    scrolling_history: HISTORY,
                    ..Config::default()
                };
                Self::Alacritty {
                    term: Box::new(Term::new(config, &size, replies.clone())),
                    parser: Processor::new(),
                    replies,
                }
            }
            #[cfg(feature = "ghostty")]
            "ghostty" => {
                let mut term = ghostty_vt::Terminal::new(ghostty_vt::TerminalOptions {
                    cols: size.cols,
                    rows: size.rows,
                    ..Default::default()
                })?;
                term.set_scrollback_max_lines(Some(HISTORY))?;
                Self::Ghostty {
                    term,
                    render: ghostty_vt::RenderState::new()?,
                    rows: ghostty_vt::render::RowIterator::new()?,
                    cells: ghostty_vt::render::CellIterator::new()?,
                }
            }
            _ => bail!("engine {name:?} not in this build"),
        })
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        match self {
            Self::Alacritty {
                term,
                parser,
                replies,
            } => {
                parser.advance(term.as_mut(), bytes);
                replies.0.take()
            }
            #[cfg(feature = "ghostty")]
            Self::Ghostty { term, .. } => {
                term.vt_write(bytes);
                term.events()
                    .filter_map(|event| match event {
                        ghostty_vt::Event::PtyWrite(bytes) => Some(bytes),
                        _ => None,
                    })
                    .collect()
            }
        }
    }

    pub fn resize(&mut self, size: GridSize) -> Result<()> {
        match self {
            Self::Alacritty { term, .. } => term.resize(size),
            #[cfg(feature = "ghostty")]
            Self::Ghostty { term, .. } => {
                term.resize(size.cols, size.rows, CELL_W.into(), CELL_H.into())?
            }
        }
        Ok(())
    }

    pub fn scroll(&mut self, lines: i32) {
        match self {
            Self::Alacritty { term, .. } => term.scroll_display(Scroll::Delta(-lines)),
            #[cfg(feature = "ghostty")]
            Self::Ghostty { term, .. } => {
                term.scroll_viewport(ghostty_vt::terminal::ScrollViewport::Delta(lines as isize))
            }
        }
    }

    pub fn frame(&mut self) -> Result<Frame> {
        let mut frame = Frame::default();
        let mut text = String::new();
        match self {
            Self::Alacritty { term, .. } => {
                let view = term.renderable_content();
                frame.alt = view.mode.contains(TermMode::ALT_SCREEN);
                frame.bracketed = view.mode.contains(TermMode::BRACKETED_PASTE);
                let cursor_row = view.cursor.point.line.0 + view.display_offset as i32;
                if view.cursor.shape != CursorShape::Hidden
                    && (0..term.screen_lines() as i32).contains(&cursor_row)
                {
                    frame.cursor = Some((cursor_row as usize, view.cursor.point.column.0));
                }
                for cell in view.display_iter {
                    if cell.flags.intersects(
                        Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN,
                    ) {
                        continue;
                    }
                    let marks = cell.zerowidth().unwrap_or_default();
                    if cell.c == ' ' && marks.is_empty() {
                        continue;
                    }
                    text.clear();
                    text.push(cell.c);
                    text.extend(marks);
                    let fg = match cell.fg {
                        Color::Spec(rgb) => rgb24(rgb.r, rgb.g, rgb.b),
                        _ => FG,
                    };
                    frame.put(
                        (cell.point.line.0 + view.display_offset as i32) as usize,
                        cell.point.column.0,
                        &text,
                        fg,
                    );
                }
            }
            #[cfg(feature = "ghostty")]
            Self::Ghostty {
                term,
                render,
                rows,
                cells,
            } => {
                use ghostty_vt::{screen::Screen, terminal::Mode};
                frame.alt = term.active_screen()? == Screen::Alternate;
                frame.bracketed = term.mode(Mode::BRACKETED_PASTE)?;
                let snapshot = render.update(term)?;
                if snapshot.cursor_visible()? {
                    frame.cursor = snapshot
                        .cursor_viewport()?
                        .map(|p| (p.y.into(), p.x.into()));
                }
                let mut row_iter = rows.update(&snapshot)?;
                let mut row = 0;
                while row_iter.next().is_some() {
                    let mut cell_iter = cells.update(&row_iter)?;
                    let mut col = 0;
                    while let Some(cell) = cell_iter.next() {
                        text.clear();
                        cell.graphemes_utf8(&mut text)?;
                        if !text.is_empty() && text != " " {
                            let fg = cell
                                .fg_color()?
                                .map_or(FG, |rgb| rgb24(rgb.r, rgb.g, rgb.b));
                            frame.put(row, col, &text, fg);
                        }
                        col += 1;
                    }
                    row += 1;
                }
            }
        }
        Ok(frame)
    }
}

fn rgb24(r: u8, g: u8, b: u8) -> u32 {
    u32::from_be_bytes([0, r, g, b])
}
