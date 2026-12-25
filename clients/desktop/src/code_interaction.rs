use super::{CodeTiles, Entry, FONT, Layout, PreviewTiles, ROW, Row, Source, Viewer, gutter};
use crate::answering::{Keys, typed_key};
use crate::settings;
use crate::palette::{HAIRLINE, INK, MUTED, RAISED, rgb};
use crate::viewer::code_nav::Aim;
use crate::viewer::code_search::{first_name, word_at};
use crate::viewer::nav_history::CodeView;
use crate::viewer::{BODY_ZOOM, CanvasHit, TILE_HEADER, ZoomText, pixels, xy};
use easl_desktop::{BoardObject, CODE_WINDOW, CodePreview, CodeRequest, Kind, Link, PreviewError, code_preview};
use gpui::{
    Context, Div, KeyDownEvent, MouseDownEvent, Pixels, Point, ShapedLine, Task, TextRun, Window, div,
    prelude::*, px, };
use std::{future::pending, ops::Range, time::Duration};
use unicode_segmentation::UnicodeSegmentation;

const FIND_HEIGHT: f32 = 23.;
type Spot = (usize, usize);

struct Selection {
    id: String,
    rev: u64,
    start: Spot,
    end: Spot,
    dragging: bool,
}

impl Selection {
    fn bounds(&self) -> (Spot, Spot) {
        (self.start.min(self.end), self.start.max(self.end))
    }

    fn range(&self, line: usize, text: &str) -> Option<Range<usize>> {
        let (start, end) = self.bounds();
        if start == end || !(start.0..=end.0).contains(&line) {
            return None;
        }
        let start = if line == start.0 { start.1 } else { 0 };
        let end = if line == end.0 { end.1 } else { text.len() };
        text.get(start..end).map(|_| start..end)
    }

    fn copy(&self, code: &CodeTiles) -> Option<String> {
        let entry = code
            .entries
            .get(&self.id)
            .filter(|e| e.version.0 == self.rev)?;
        let (start, end) = self.bounds();
        let mut copy = String::new();
        for line in start.0..=end.0 {
            let text = entry.line(line)?;
            let range = self.range(line, text)?;
            if line != start.0 {
                copy.push('\n');
            }
            copy.push_str(&text[range]);
        }
        Some(copy)
    }
}

#[derive(Clone)]
struct Match {
    line: usize,
    bytes: Range<usize>,
}

enum Search {
    Empty,
    Running,
    Found(Match),
    Missing,
    Failed,
}

struct Find {
    id: String,
    rev: u64,
    query: String,
    result: Search,
    task: Option<Task<()>>,
    replace: bool,
}

#[derive(Default)]
pub(in crate::viewer) struct CodeInput {
    selection: Option<Selection>,
    find: Option<Find>,
}

impl CodeInput {
    pub(in crate::viewer) fn dragging(&self) -> bool {
        self.selection.as_ref().is_some_and(|s| s.dragging)
    }

    pub(in crate::viewer) fn finding(&self) -> bool {
        self.find.is_some()
    }

    /// The tile `id` went from one revision to another, and shows the same source.
    pub(in crate::viewer) fn revise(&mut self, id: &str, from: u64, to: u64) {
        if let Some(selection) = self.selection.as_mut().filter(|s| s.id == id && s.rev == from) {
            selection.rev = to;
        }
        if let Some(find) = self.find.as_mut().filter(|f| f.id == id && f.rev == from) {
            find.rev = to;
        }
    }

    pub(super) fn style(
        &self,
        id: &str,
        rev: u64,
        line: usize,
        text: &str,
    ) -> [Option<Range<usize>>; 2] {
        let selected = self
            .selection
            .as_ref()
            .filter(|s| s.id == id && s.rev == rev)
            .and_then(|s| s.range(line, text));
        let matched = self
            .find
            .as_ref()
            .filter(|f| f.id == id && f.rev == rev)
            .and_then(|f| match &f.result {
                Search::Found(found)
                    if found.line == line && text.get(found.bytes.clone()) == Some(&f.query) =>
                {
                    Some(found.bytes.clone())
                }
                _ => None,
            });
        [selected, matched]
    }

    pub(super) fn bar(&self, id: &str, rev: u64, layout: Layout) -> Option<Div> {
        let find = self.find.as_ref().filter(|f| f.id == id && f.rev == rev)?;
        let status = match &find.result {
            Search::Empty => "Enter: next · Esc: close".into(),
            Search::Running => "Searching…".into(),
            Search::Found(found) => format!("Line {} · Enter: next", found.line),
            Search::Missing => "No matches in preview".into(),
            Search::Failed => "Could not search source".into(),
        };
        let zoom = layout.zoom as f32;
        let px = |length: f32| px(length * zoom);
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                // Over the tile's title.
                .top(pixels(2. - layout.top))
                .h(px(FIND_HEIGHT))
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(8.))
                .text_size(px(FONT))
                .line_height(px(ROW as f32))
                .bg(rgb(RAISED))
                .border_t_1()
                .border_color(rgb(HAIRLINE))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(INK))
                        .child(ZoomText::new(if find.query.is_empty() {
                            "Find: ▏".into()
                        } else {
                            format!("Find: {}▏", find.query)
                        }, zoom)),
                )
                .child(div().flex_none().text_color(rgb(MUTED)).child(ZoomText::new(status, zoom))),
        )
    }
}

impl<K: Source> PreviewTiles<K> {
    /// The line under `at`, counted from 1, and the window that holds it.
    pub(in crate::viewer) fn row_at(&self, id: &str, layout: Layout, at: [f64; 2]) -> Option<(usize, &CodePreview)> {
        let entry = self.entries.get(id)?;
        let (_, shown, _) = entry.position(layout.count)?;
        let row = (at[1] - layout.rows.y) / layout.row();
        let line = entry.moved(shown, row.max(0.)) as usize + 1;
        let window = entry.windows.iter().flatten().find(|w| (w.start..w.start + w.lines.len()).contains(&line))?;
        layout.rows.contains(at).then_some((line, window))
    }
}

impl Entry {
    fn line(&self, line: usize) -> Option<&gpui::SharedString> {
        self.windows
            .iter()
            .flatten()
            .find_map(|w| w.lines.get(line.checked_sub(w.start)?))
    }

    /// The row at `at`, what it shows, and how far into that `at` is, both at the size that text has at 100%.
    fn shaped(&self, layout: Layout, at: [f64; 2], window: &mut Window) -> Option<(Row, ShapedLine, Pixels)> {
        let (_, shown, _) = self.position(layout.count)?;
        let latest = self.windows[0].as_ref()?;
        let total = latest.total;
        let y = (at[1] - layout.rows.y).clamp(0., layout.rows.h - 0.01);
        let last = self.moved(total as f64, -1.);
        let place = self.moved(shown, y / layout.row()).min(last);
        let holder = self.windows.iter().flatten().find(|w| (w.start..w.start + w.lines.len()).contains(&(place as usize + 1)))?;
        let row = self.rows_from(holder, place).next()?;
        let text = row.text(self.line(row.line)?);
        let origin = layout.rows.x + f64::from(gutter(total)) * layout.scale + 8. * layout.zoom;
        let x = pixels((at[0] - origin) / layout.scale);
        let run = TextRun {
            len: text.len(),
            font: gpui::font(settings::mono()),
            color: rgb(INK).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window
            .text_system()
            .shape_line(text, px(FONT), &[run], None);
        Some((row, shaped, x))
    }

    fn point(&self, layout: Layout, at: [f64; 2], window: &mut Window) -> Option<Spot> {
        let (row, shaped, x) = self.shaped(layout, at, window)?;
        Some((row.line, row.byte(shaped.closest_index_for_x(x))))
    }

    /// The character under `at`.
    fn aim(&self, layout: Layout, at: [f64; 2], window: &mut Window) -> Option<Aim> {
        let (row, shaped, x) = self.shaped(layout, at, window)?;
        let at = shaped.index_for_x(x).filter(|at| x >= px(0.) && *at >= row.indent)?;
        Some(Aim { line: row.line, at: row.byte(at), text: self.line(row.line)?.clone() })
    }
}

impl CodeTiles {
    pub(in crate::viewer) fn view(&self, id: &str) -> Option<CodeView> {
        self.entries.get(id).map(|entry| (entry.target.unwrap_or(entry.shown), entry.revealed))
    }

    pub(in crate::viewer) fn restore(&mut self, id: &str, (row, marked): CodeView) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.target = Some(row);
            entry.revealed = marked;
        } else {
            self.jump(id, marked.unwrap_or(row as usize + 1));
        }
    }
}

impl Viewer {
    pub(in crate::viewer) fn code_selected_text(&self, id: &str) -> Option<String> {
        let selection = self.code_input.selection.as_ref().filter(|s| s.id == id)?;
        selection.copy(&self.code).filter(|text| !text.is_empty())
    }

    /// What a command means that no pointer aims: the start of the selected text, or else the
    /// first name from the tile's marked line, or its top row, down through the rows in view.
    pub(in crate::viewer) fn code_aim(&self, tile: &BoardObject) -> Option<Aim> {
        let entry = self.code.entries.get(&tile.id)?;
        let aim = |line: usize, from: usize| {
            let text = entry.line(line)?;
            let at = if word_at(text, from).is_some() { from } else { from + first_name(text.get(from..)?)? };
            Some(Aim { line, at, text: text.clone() })
        };
        if let Some(selection) = self.code_input.selection.as_ref().filter(|s| s.id == tile.id && s.start != s.end) {
            let ((line, from), _) = selection.bounds();
            return aim(line, from);
        }
        let rows = Layout::new(tile, self.camera.screen_frame(tile.frame), self.camera.zoom()).map_or(1, |layout| layout.count);
        let top = entry.shown.floor() as usize + 1;
        let end = entry.moved(entry.shown, rows as f64).ceil() as usize + 1;
        let marked = entry.revealed.or(entry.windows[0].as_ref()?.highlight.map(|(first, _)| first));
        let first = marked.filter(|line| (top..end).contains(line)).unwrap_or(top);
        (first..end).find_map(|line| aim(line, first_name(entry.line(line)?)?))
    }

    pub(in crate::viewer) fn code_press(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let hit = (|| {
            if event.modifiers.shift {
                return None;
            }
            let at = xy(event.position);
            let scene = self.scene.as_ref()?;
            let object = Self::object_at(
                scene,
                self.camera,
                CanvasHit::Select { shapes: false },
                self.edits.preview(),
                at,
                self.active_group(scene).map(BoardObject::members),
            )?;
            if object.kind != Kind::Code || !self.content_hit(&object.id, event.position, window) {
                return None;
            }
            let frame = self.camera.screen_frame(object.frame);
            if self.selection.single() == Some(object.id.as_str())
                && self.edit_scene().is_some()
                && !self.edits.busy()
                && crate::viewer::Handle::at(frame, at).is_some()
            {
                return None;
            }
            if self
                .code_input
                .find
                .as_ref()
                .is_some_and(|find| find.id == object.id && find.rev == object.rev)
                && at[1] < frame.y + 1. + TILE_HEADER * self.camera.zoom()
            {
                return Some(None);
            }
            let layout = Layout::new(object, frame, self.camera.zoom())?;
            if !layout.rows.contains(at) {
                return None;
            }
            let entry = self.code.entries.get(&object.id)?;
            let point = entry.point(layout, at, window)?;
            let aim = (entry.version.0 == object.rev && event.modifiers.secondary(cx)).then(|| entry.aim(layout, at, window));
            Some(Some((object.id.clone(), object.rev, point, aim)))
        })();
        match hit {
            Some(Some((id, _, _, Some(aim)))) => {
                self.leave_tile(window, cx);
                self.selection.select(&id);
                if let Some(aim) = aim.filter(|_| event.click_count == 1) {
                    self.code_click(id, aim, event.modifiers.alt, window, cx);
                }
                cx.notify();
                true
            }
            Some(Some((id, rev, point, None))) => {
                let rev = self.code.follow_interaction(&id, rev);
                self.leave_tile(window, cx);
                self.selection.select(&id);
                self.code_input.selection = Some(Selection {
                    id,
                    rev,
                    start: point,
                    end: point,
                    dragging: true,
                });
                cx.notify();
                true
            }
            Some(None) => true,
            None => {
                self.code_input = CodeInput::default();
                false
            }
        }
    }

    pub(in crate::viewer) fn code_drag(
        &mut self,
        at: Point<Pixels>,
        down: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(s) = self.code_input.selection.as_mut().filter(|s| s.dragging) else {
            return false;
        };
        s.dragging = down;
        let point = (|| {
            let object = self.scene.as_ref()?.object(&s.id)?;
            if self.code.follow_interaction(&s.id, object.rev) != s.rev {
                return None;
            }
            let layout = Layout::new(
                object,
                self.camera.screen_frame(object.frame),
                self.camera.zoom(),
            )?;
            self.code.entries.get(&s.id)?.point(layout, xy(at), window)
        })();
        if let Some(point) = point
            && point != s.end
        {
            s.end = point;
            cx.notify();
        }
        true
    }

    pub(in crate::viewer) fn in_code_find(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        open: bool,
    ) -> bool {
        let Some(object) = self
            .selection
            .single()
            .and_then(|id| self.scene.as_ref()?.object(id))
            .filter(|object| object.kind == Kind::Code)
            .filter(|o| {
                self.camera.zoom() >= BODY_ZOOM && Layout::new(o, self.camera.screen_frame(o.frame), self.camera.zoom())
                    .is_some_and(|layout| self.viewport(window).intersects(layout.rows))
                    && self
                        .code
                        .entries
                        .get(&o.id)
                        .and_then(|entry| entry.windows[0].as_ref())
                        .is_some_and(|preview| preview.total > 0)
            })
        else {
            return false;
        };
        if open {
            if let Some(find) = self
                .code_input
                .find
                .as_mut()
                .filter(|f| f.id == object.id && f.rev == object.rev)
            {
                find.replace = true;
            } else {
                self.code_input.find = Some(Find {
                    id: object.id.clone(),
                    rev: object.rev,
                    query: String::new(),
                    task: None,
                    result: Search::Empty,
                    replace: false,
                });
            }
            cx.notify();
        }
        true
    }

    pub(in crate::viewer) fn code_key(
        &mut self,
        event: &KeyDownEvent,
        held: bool,
        find_binding: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.keyboard.is_focused(window) || !matches!(self.answering.keys(), Keys::Browse) {
            return false;
        }
        let typed = typed_key(event);
        let key = typed.key.as_str();
        let m = typed.modifiers;
        let primary = (m.control != m.platform) && !m.alt && !m.function;
        if find_binding
            && (m.modified() || self.code_input.find.is_none())
            && self.in_code_find(window, cx, !held)
        {
            cx.stop_propagation();
            return true;
        }
        let object = self
            .selection
            .single()
            .and_then(|id| self.scene.as_ref()?.object(id))
            .filter(|object| object.kind == Kind::Code);
        if let Some(find) = &mut self.code_input.find {
            if !object.is_some_and(|o| o.id == find.id && o.rev == find.rev) {
                self.code_input.find = None;
                return false;
            }
            cx.stop_propagation();
            match key {
                "escape" if !m.modified() => {
                    self.code_input.find = None;
                    self.latch_key();
                }
                "enter" if !m.control && !m.platform && !m.alt && !held => {
                    self.search_code(m.shift, false, window, cx)
                }
                "a" if primary && !m.shift => find.replace = true,
                "backspace" if !m.control && !m.platform && !m.alt => {
                    let end = if find.replace {
                        0
                    } else {
                        find.query
                            .grapheme_indices(true)
                            .next_back()
                            .map_or(0, |(at, _)| at)
                    };
                    find.query.truncate(end);
                    find.replace = false;
                    self.search_code(false, true, window, cx);
                }
                _ if !m.control
                    && !m.platform
                    && let Some(text) = typed.key_char.as_deref()
                    && !text.chars().any(char::is_control) =>
                {
                    if std::mem::take(&mut find.replace) {
                        find.query.clear();
                    }
                    if find.query.len() + text.len() <= 512 {
                        find.query.push_str(text);
                        self.search_code(false, true, window, cx);
                    }
                }
                _ => {}
            }
            cx.notify();
            return true;
        }
        if primary
            && key == "c"
            && let Some(s) = self
                .code_input
                .selection
                .as_ref()
                .filter(|s| object.is_some_and(|o| o.id == s.id))
            && let Some(text) = s.copy(&self.code)
        {
            cx.stop_propagation();
            if !held {
                crate::clipboard::write(cx, text).detach();
            }
            return true;
        }
        false
    }

    fn search_code(
        &mut self,
        reverse: bool,
        changed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(find) = &mut self.code_input.find else {
            return;
        };
        find.task = None;
        if find.query.is_empty() {
            find.result = Search::Empty;
            return;
        }
        let Some((scene, link)) = self.scene.as_ref().zip(self.code.link.as_ref()) else {
            return;
        };
        let Some(opening) = &scene.opening else {
            return;
        };
        let Some(entry) = self.code.entries.get(&find.id) else {
            return;
        };
        let Some(preview) = &entry.windows[0] else {
            return;
        };
        let first = entry.shown.floor() as usize + 1;
        let from = match &find.result {
            Search::Found(found) if !changed => (found.line, found.bytes.start),
            _ if reverse => (first, usize::MAX),
            _ => (first, 0),
        };
        let total = preview.total;
        let link = link.clone();
        let (board, opening, id, query, rev) = (
            scene.board.clone(),
            opening.clone(),
            find.id.clone(),
            find.query.clone(),
            find.rev,
        );
        find.result = Search::Running;
        let work = cx.background_executor().spawn(async move {
            if changed {
                smol::Timer::after(Duration::from_millis(120)).await;
            }
            find_source(
                &link,
                CodeRequest {
                    board: &board,
                    opening: &opening,
                    id: &id,
                    rev,
                    start: None,
                },
                &query,
                total,
                from,
                reverse,
                changed,
            )
            .await
        });
        find.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |viewer, _, cx| {
                let Some(find) = &mut viewer.code_input.find else {
                    return;
                };
                find.result = match result {
                    Ok(Some(found)) => {
                        viewer.code.jump(&find.id, found.line);
                        Search::Found(found)
                    }
                    Ok(None) => Search::Missing,
                    Err(_) => Search::Failed,
                };
                cx.notify();
            });
        }));
    }
}

fn line_match(
    text: &str,
    query: &str,
    reverse: bool,
    allowed: impl Fn(usize) -> bool,
) -> Option<Range<usize>> {
    let at = if reverse {
        text.rmatch_indices(query).find(|(at, _)| allowed(*at))?.0
    } else {
        text.match_indices(query).find(|(at, _)| allowed(*at))?.0
    };
    Some(at..at + query.len())
}

async fn find_source(
    link: &Link,
    mut request: CodeRequest<'_>,
    query: &str,
    total: usize,
    from: Spot,
    reverse: bool,
    changed: bool,
) -> Result<Option<Match>, PreviewError> {
    if total == 0 {
        return Ok(None);
    }
    let from = (from.0.min(total), from.1);
    let passes = if reverse {
        [(1, from.0), (from.0, total)]
    } else {
        [(from.0, total), (1, from.0)]
    };
    for (pass, (lo, hi)) in passes.into_iter().enumerate() {
        let (mut left, mut right) = (lo, hi);
        while left <= right {
            let start = if reverse {
                left.max(right.saturating_sub(CODE_WINDOW - 1))
            } else {
                left
            };
            request.start = Some(start);
            let preview = code_preview(link, CodeRequest { ..request }, pending()).await?;
            if preview.start != start || preview.total != total {
                return Ok(None);
            }
            let stop = (preview.lines.len() + start).min(right + 1);
            let locate = |line: usize| {
                let text = &preview.lines[line - start];
                let bytes = line_match(text, query, reverse, |at| {
                    if line != from.0 {
                        return true;
                    }
                    if pass == 1 {
                        return if reverse { at >= from.1 } else { at <= from.1 };
                    }
                    if reverse {
                        at < from.1
                    } else {
                        at > from.1 || changed && at == from.1
                    }
                })?;
                Some(Match { line, bytes })
            };
            let found = if reverse {
                (start..stop).rev().find_map(locate)
            } else {
                (start..stop).find_map(locate)
            };
            if found.is_some() {
                return Ok(found);
            }
            if reverse {
                right = start - 1;
            } else {
                left = stop;
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_search_respects_byte_ranges_in_both_directions() {
        let text = "aπ aπ aπ";
        assert_eq!(line_match(text, "π", false, |at| at > 1), Some(5..7));
        assert_eq!(line_match(text, "π", true, |at| at < 9), Some(5..7));
        assert_eq!(line_match(text, "π", false, |at| at > 9), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn view_history_leaves_code_find_open_and_typing() {
        use crate::viewer::{app_menu::Invoke, shortcuts_config::Action, tests::{press_viewer_key, with_keyboard_board}};
        use gpui::{EntityInputHandler as _, Keystroke};
        use serde_json::json;

        let tile = |id, kind, x| json!({
            "id": id, "type": kind, "rev": 1, "z": 0,
            "frame": {"x": x, "y": 0, "w": 300, "h": 200}, "props": {}
        });
        with_keyboard_board(
            json!([tile("obj_before", "note", 0), tile("obj_code", "code", 2000),
                   tile("obj_after", "note", 4000)]),
            |cx, handle| {
                handle.update(cx, |viewer, window, cx| {
                    viewer.selection.select("obj_before");
                    for id in ["obj_code", "obj_after"] {
                        let frame = viewer.scene.as_ref().unwrap().object(id).unwrap().frame;
                        viewer.show_link_target(id, frame, window);
                    }
                    viewer.menu_invoke(&Invoke(Action::NavigateBack), window, cx);
                    viewer.code_input.find = Some(Find {
                        id: "obj_code".into(), rev: 1, query: "need".into(),
                        result: Search::Missing, task: None, replace: false,
                    });
                    let before = viewer.camera.offset;
                    for action in [Action::NavigateBack, Action::NavigateForward] {
                        viewer.menu_invoke(&Invoke(action), window, cx);
                        assert_eq!(viewer.selection.single(), Some("obj_code"));
                        assert_eq!(viewer.camera.offset, before);
                        assert_eq!(viewer.code_input.find.as_ref().unwrap().query, "need");
                    }
                    viewer.key_down(&KeyDownEvent {
                        native_key_code: None,
                        keystroke: Keystroke { key: "l".into(), key_char: Some("l".into()), modifiers: Default::default() },
                        is_held: false, prefer_character_input: false,
                    }, window, cx);
                    assert_eq!(viewer.code_input.find.as_ref().unwrap().query, "needl");

                    press_viewer_key(viewer, window, cx, "escape");
                    assert!(!viewer.code_input.finding());
                    viewer.focus_composer(window, cx);
                    viewer.replace_text_in_range(None, "draft", window, cx);
                    for action in [Action::NavigateBack, Action::NavigateForward] {
                        viewer.menu_invoke(&Invoke(action), window, cx);
                        assert_eq!(viewer.camera.offset, before);
                        assert!(viewer.composer.focused());
                    }
                }).unwrap();
            },
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn forward_leaves_a_code_text_drag_in_place_until_release() {
        use crate::viewer::tests::{press_viewer_key, with_keyboard_board};
        use gpui::point;
        use serde_json::json;

        with_keyboard_board(
            json!([
                {"id": "obj_code", "type": "code", "rev": 1, "z": 0,
                 "frame": {"x": 10, "y": 10, "w": 350, "h": 250}, "props": {"path": "src/main.rs"}},
                {"id": "obj_note", "type": "note", "rev": 1, "z": 1,
                 "frame": {"x": 4000, "y": 0, "w": 350, "h": 250}, "props": {}}
            ]),
            |cx, handle| {
                handle
                    .update(cx, |viewer, window, cx| {
                        viewer.selection.select("obj_code");
                        let far = viewer
                            .scene
                            .as_ref()
                            .unwrap()
                            .object("obj_note")
                            .unwrap()
                            .frame;
                        viewer.show_link_target("obj_note", far, window);
                        press_viewer_key(viewer, window, cx, "ctrl-[");
                        viewer.code_input.selection = Some(Selection {
                            id: "obj_code".into(),
                            rev: 1,
                            start: (1, 0),
                            end: (1, 4),
                            dragging: true,
                        });
                        let camera = viewer.camera.offset;

                        press_viewer_key(viewer, window, cx, "ctrl-]");
                        assert_eq!(viewer.selection.single(), Some("obj_code"));
                        assert_eq!(viewer.camera.offset, camera);
                        assert_eq!(
                            viewer.code_input.style("obj_code", 1, 1, "fn main()")[0],
                            Some(0..4),
                        );

                        assert!(viewer.code_drag(point(px(40.), px(40.)), false, window, cx));
                        press_viewer_key(viewer, window, cx, "ctrl-]");
                        assert_eq!(viewer.selection.single(), Some("obj_note"));
                    })
                    .unwrap();
            },
        );
    }
}
