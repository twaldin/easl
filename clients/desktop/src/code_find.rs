//! Find in a Code tile: every place in its file that holds what is typed, how many there are, and the
//! bar that goes through them.

use super::super::style::floating;
use super::super::tile_frame::control;
use super::super::zoom_text::ZoomText;
use super::{CodeTiles, Entry, FONT, Layout, ROW, Viewer};
use crate::palette::{FOUND, FOUND_CURRENT, INK, MUTED, SELECTED_TEXT, rgb};
use crate::settings;
use crate::viewer::icons::{self, Icon};
use easl_desktop::{CODE_WINDOW, CodeRequest, code_preview};
use gpui::{Context, Div, MouseButton, MouseDownEvent, SharedString, Stateful, Task, div, prelude::*, px};
use regex::{Regex, RegexBuilder};
use std::{collections::BTreeMap, future::pending, ops::Range};
use unicode_segmentation::UnicodeSegmentation;

/// The most places it goes through: a letter can be in every line of a long file.
const MOST: usize = 10_000;
/// The longest text it looks for, in bytes.
const LONGEST: usize = 512;
/// The size of the bar and how far it is from the edges of the text, at 100%.
const WIDTH: f64 = 300.;
const HEIGHT: f64 = 30.;
const MARGIN: f64 = 8.;
/// What the bar has beside its field.
const BESIDE: f64 = 146.;

/// A line, counted from 1, and a byte in it.
type Spot = (usize, usize);

#[derive(Debug, PartialEq)]
struct Match {
    line: usize,
    bytes: Range<usize>,
}

impl Match {
    fn spot(&self) -> Spot {
        (self.line, self.bytes.start)
    }
}

#[derive(PartialEq)]
enum Read {
    Running,
    Done,
    Failed,
}

pub(super) struct Find {
    pub(super) id: String,
    pub(super) rev: u64,
    pub(super) query: String,
    words: Option<Regex>,
    /// What is typed next takes the place of all of it.
    pub(super) replace: bool,
    /// The file as far as it has been read, by the first line of each part.
    parts: BTreeMap<usize, Vec<SharedString>>,
    read: Read,
    reading: Option<Task<()>>,
    /// In the order of the file.
    matches: Vec<Match>,
    /// The one of them it is at.
    at: Option<usize>,
    /// Where it looks for that from.
    from: Spot,
}

impl Find {
    pub(super) fn new(id: String, rev: u64, from: usize) -> Self {
        Self {
            id, rev, query: String::new(), words: None, replace: false, parts: BTreeMap::new(), read: Read::Running,
            reading: None, matches: Vec::new(), at: None, from: (from, 0),
        }
    }

    fn line(&self, line: usize) -> Option<&SharedString> {
        let (first, lines) = self.parts.range(..=line).next_back()?;
        lines.get(line - first)
    }

    pub(super) fn look_for(&mut self, query: String) {
        // Any text is a pattern once it is escaped, and `LONGEST` keeps that small.
        self.words = Some(&query).filter(|query| !query.is_empty())
            .and_then(|query| RegexBuilder::new(&regex::escape(query)).case_insensitive(true).build().ok());
        self.query = query;
        self.replace = false;
        (self.at, self.matches) = (None, Vec::new());
        for (first, lines) in &self.parts {
            collect(self.words.as_ref(), *first, lines, &mut self.matches);
        }
        self.settle();
    }

    /// Takes the lines from `first` on, as the file is read from the part at `from` to its end and then
    /// from its start.
    fn take(&mut self, first: usize, lines: Vec<SharedString>) {
        let place = self.matches.partition_point(|found| found.line < first);
        let later = self.matches.split_off(place);
        collect(self.words.as_ref(), first, &lines, &mut self.matches);
        if let Some(at) = self.at.as_mut().filter(|at| **at >= place) {
            *at += self.matches.len() - place;
        }
        self.matches.extend(later);
        self.parts.insert(first, lines);
        self.settle();
    }

    /// Goes to the first match from `from` on, once it is known which that is.
    fn settle(&mut self) {
        if self.at.is_none() {
            let after = self.matches.partition_point(|found| found.spot() < self.from);
            self.at = if after < self.matches.len() {
                Some(after)
            } else {
                (self.read != Read::Running && !self.matches.is_empty()).then_some(0)
            };
        }
    }

    fn step(&mut self, back: bool) {
        let count = self.matches.len();
        if count > 0 {
            let at = self.at.map_or(if back { count - 1 } else { 0 }, |at| (at + if back { count - 1 } else { 1 }) % count);
            self.at = Some(at);
            self.from = self.matches[at].spot();
        }
    }

    /// The file is not what it was when it was read.
    fn stale(&self, entry: &Entry) -> bool {
        entry.windows.iter().flatten().any(|window| {
            window.lines.iter().zip(window.start..).any(|(text, line)| self.line(line).is_some_and(|had| had != text))
        })
    }

    fn status(&self) -> String {
        let count = self.matches.len();
        let more = if count >= MOST { "+" } else { "" };
        match (&self.read, self.at) {
            _ if self.query.is_empty() => String::new(),
            (_, Some(at)) => format!("{} of {count}{more}", at + 1),
            (Read::Running, None) => "…".into(),
            (Read::Failed, None) => "Can't read it".into(),
            (Read::Done, None) => "No results".into(),
        }
    }

    /// What it marks of `text`, the line `line` of the tile.
    pub(super) fn marks(&self, line: usize, text: &str) -> impl Iterator<Item = (Range<usize>, u32)> {
        let first = self.matches.partition_point(|found| found.line < line);
        // A file that has changed since is marked only where it says the same.
        let same = self.matches.get(first).is_some_and(|found| found.line == line)
            && self.line(line).is_some_and(|had| had == text);
        self.matches.iter().enumerate().skip(first).take_while(move |(_, found)| same && found.line == line)
            .map(|(at, found)| (found.bytes.clone(), if self.at == Some(at) { FOUND_CURRENT } else { FOUND }))
    }

    /// The bar at the right over the first rows of the tile.
    pub(super) fn bar(&self, layout: Layout, cx: &Context<Viewer>) -> Stateful<Div> {
        let zoom = layout.zoom as f32;
        let px = |length: f64| px(length as f32 * zoom);
        let wide = WIDTH.min(layout.rows.w / layout.zoom - 2. * MARGIN);
        let id = self.id.clone();
        let press = |act: fn(&mut Viewer, &mut Context<Viewer>)| {
            let id = id.clone();
            cx.listener(move |viewer: &mut Viewer, event: &MouseDownEvent, window, cx| {
                if viewer.content_hit(&id, event.position, window) {
                    cx.stop_propagation();
                    act(viewer, cx);
                    cx.notify();
                }
            })
        };
        let button = |name: &'static str, icon: Icon, text: &'static str, act: fn(&mut Viewer, &mut Context<Viewer>)| {
            control(name.into(), icon, text.into(), zoom, gpui::px(11.)).on_mouse_down(MouseButton::Left, press(act))
        };
        // The end of what is typed shows, with the caret.
        let long = self.query.chars().count() as f64 * f64::from(FONT) * 0.6 > wide - BESIDE - 12.;
        let field = div().flex_1().min_w_0().overflow_hidden().flex().items_center().when(long, |field| field.justify_end())
            .font_family(settings::mono());
        let field = if self.query.is_empty() {
            field.child("▏").child(div().text_color(rgb(MUTED)).child(ZoomText::new("Find", zoom)))
        } else {
            field.child(div().flex_none().when(self.replace, |text| text.bg(rgb(SELECTED_TEXT)))
                    .child(ZoomText::new(self.query.clone(), zoom)))
                .when(!self.replace, |field| field.child("▏"))
        };
        floating(div()).id("code-find").occlude().absolute().top(px(0.)).right(px(MARGIN)).w(px(wide)).h(px(HEIGHT))
            .rounded(px(6.)).pl(px(10.)).pr(px(4.)).flex().items_center()
            .font_family(settings::ui_font()).text_size(px(f64::from(FONT))).line_height(px(ROW)).text_color(rgb(INK))
            .on_mouse_down(MouseButton::Left, press(|_, _| {}))
            .child(field)
            .child(div().flex_none().px(px(6.)).text_color(rgb(MUTED)).child(ZoomText::new(self.status(), zoom)))
            .child(button("code-find-previous", icons::UP, "Previous Match   Shift+Enter", |viewer, cx| viewer.step_code_find(true, cx)))
            .child(button("code-find-next", icons::DOWN, "Next Match   Enter", |viewer, cx| viewer.step_code_find(false, cx)))
            .child(button("code-find-close", icons::CLOSE, "Close   Esc", |viewer, _| viewer.code_input.find = None))
    }
}

/// Adds the places in `lines`, the first of which is `first`, that hold `words`.
fn collect(words: Option<&Regex>, first: usize, lines: &[SharedString], matches: &mut Vec<Match>) {
    let Some(words) = words else { return };
    let room = MOST.saturating_sub(matches.len());
    matches.extend(lines.iter().zip(first..).flat_map(|(text, line)| {
        words.find_iter(text).map(move |found| Match { line, bytes: found.range() })
    }).take(room));
}

/// Where the parts of a file of `total` lines start: the one with `line` first, and round its end.
fn parts(line: usize, total: usize) -> impl Iterator<Item = usize> {
    let count = total.div_ceil(CODE_WINDOW);
    let first = (line.clamp(1, total.max(1)) - 1) / CODE_WINDOW;
    (first..count).chain(0..first).map(|part| part * CODE_WINDOW + 1)
}

impl CodeTiles {
    /// Brings `spot` into view, clear of the bar, if it is not there.
    fn show_spot(&mut self, id: &str, (line, byte): Spot, layout: Layout) {
        let Some(entry) = self.entries.get_mut(id) else { return };
        let Some((_, _, now)) = entry.position(layout.count) else { return };
        let row = entry.wraps.get(&(line - 1)).map_or(0, |(starts, _)| starts.partition_point(|start| *start <= byte));
        let place = (line - 1) as f64 + row as f64 / entry.rows_of(line - 1);
        let (row, count) = (entry.between(now, place), layout.count as f64);
        let covered = (HEIGHT * layout.zoom / layout.row()).ceil().min(count - 1.);
        if row < covered || row + 1. > count {
            entry.target = Some(entry.moved(place, -(count / 3.).floor().max(covered)).max(0.));
            entry.direction = if row < covered { -1. } else { 1. };
        }
    }
}

impl Viewer {
    /// Reads the file of the tile that Find is in, from what the tile shows on.
    pub(super) fn read_code_find(&mut self, cx: &mut Context<Self>) {
        let Some(find) = &mut self.code_input.find else { return };
        let Some(preview) = self.code.entries.get(&find.id).and_then(|entry| entry.windows[0].as_ref()) else { return };
        (find.read, find.at) = (Read::Running, None);
        find.parts.clear();
        find.matches.clear();
        let mut starts = parts(find.from.0, preview.total);
        find.reading = Some(cx.spawn(async move |this, cx| {
            let mut next = starts.next();
            while let Some(start) = next {
                let Ok(Some((link, board, opening, id, rev))) = this.update(cx, |viewer, _| {
                    let find = viewer.code_input.find.as_ref()?;
                    let scene = viewer.scene.as_ref()?;
                    Some((viewer.code.link.clone()?, scene.board.clone(), scene.opening.clone()?, find.id.clone(), find.rev))
                }) else { return };
                let page = cx.background_executor().spawn(async move {
                    let request = CodeRequest { board: &board, opening: &opening, id: &id, rev, start: Some(start) };
                    code_preview(&link, request, pending()).await
                }).await;
                let Ok(()) = this.update(cx, |viewer, cx| {
                    let Some(find) = &mut viewer.code_input.find else { return };
                    let was = find.at.is_some();
                    match page {
                        Ok(page) if page.start == start => {
                            find.take(start, page.lines);
                            next = starts.next();
                            if next.is_none() {
                                find.read = Read::Done;
                            }
                        }
                        // The tile moved on the board meanwhile, which makes another revision of it.
                        _ if find.rev != rev => return,
                        _ => {
                            find.read = Read::Failed;
                            next = None;
                        }
                    }
                    find.settle();
                    if !was {
                        viewer.show_code_match();
                    }
                    cx.notify();
                }) else { return };
            }
        }));
    }

    pub(super) fn step_code_find(&mut self, back: bool, cx: &mut Context<Self>) {
        let Some(find) = &mut self.code_input.find else { return };
        if self.code.entries.get(&find.id).is_some_and(|entry| find.stale(entry)) {
            return self.read_code_find(cx);
        }
        find.step(back);
        self.show_code_match();
    }

    /// Looks for `query`, or for what is typed without its last letter.
    pub(super) fn type_code_find(&mut self, typed: Option<&str>) {
        let Some(find) = &mut self.code_input.find else { return };
        let mut query = if find.replace { String::new() } else { std::mem::take(&mut find.query) };
        match typed {
            Some(text) if query.len() + text.len() <= LONGEST => query.push_str(text),
            Some(_) => {}
            None => query.truncate(query.grapheme_indices(true).next_back().map_or(0, |(at, _)| at)),
        }
        find.look_for(query);
        self.show_code_match();
    }

    fn show_code_match(&mut self) {
        let Some(find) = &self.code_input.find else { return };
        let Some(found) = find.at.and_then(|at| find.matches.get(at)) else { return };
        let layout = self.scene.as_ref().and_then(|scene| scene.object(&find.id))
            .and_then(|object| Layout::new(object, self.camera.screen_frame(object.frame), self.camera.zoom()));
        if let Some(layout) = layout {
            self.code.show_spot(&find.id, found.spot(), layout);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<SharedString> {
        text.lines().map(|line| SharedString::from(line.to_owned())).collect()
    }

    fn at(find: &Find) -> Option<Spot> {
        find.at.map(|at| find.matches[at].spot())
    }

    #[test]
    fn find_goes_from_where_the_tile_is_and_round_the_end_whatever_the_case() {
        let mut find = Find::new("obj_code".into(), 1, 3);
        find.look_for("π total".into());
        find.take(1, lines("let Π Total = 1;\n\nlet x = π total + Π TOTAL;\nend"));
        assert_eq!(at(&find), Some((3, 8)));
        assert_eq!(find.status(), "2 of 3");
        find.step(false);
        find.step(false);
        assert_eq!((at(&find), find.status()), (Some((1, 4)), "1 of 3".into()));
        find.step(true);
        assert_eq!(at(&find), Some((3, 19)));
        // The letters count, not what they mean in a pattern.
        find.look_for("x.".into());
        find.read = Read::Done;
        assert_eq!(find.status(), "No results");
    }

    #[test]
    fn a_match_found_while_the_file_is_read_stays_the_one_it_is_at() {
        assert_eq!(parts(250, 550).collect::<Vec<_>>(), [201, 401, 1]);
        let mut find = Find::new("obj_code".into(), 1, 250);
        find.look_for("needle".into());
        find.take(201, lines("needle"));
        // It may not be the first one from line 250 on, as line 401 is not read yet.
        assert_eq!((at(&find), find.status()), (None, "…".into()));
        find.take(401, lines("a needle"));
        assert_eq!((at(&find), find.status()), (Some((401, 2)), "2 of 2".into()));
        find.take(1, lines("needle\nneedle"));
        assert_eq!((at(&find), find.status()), (Some((401, 2)), "4 of 4".into()));
        assert_eq!(find.marks(401, "a needle").collect::<Vec<_>>(), [(2..8, FOUND_CURRENT)]);
        assert_eq!(find.marks(401, "a new line").count(), 0);
    }
}
