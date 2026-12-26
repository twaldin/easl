use super::find::Find;
use super::{CodeTiles, Entry, FONT, Layout, PreviewTiles, Row, Source, Viewer, gutter};
use crate::answering::{Keys, typed_key};
use crate::settings;
use crate::palette::{FOUND_CURRENT, INK, rgb};
use crate::viewer::code_nav::Aim;
use crate::viewer::code_search::{first_name, word_at};
use crate::viewer::nav_history::CodeView;
use crate::viewer::{BODY_ZOOM, CanvasHit, pixels, xy};
use easl_desktop::{BoardObject, CodePreview, Frame, Kind};
use gpui::{Context, KeyDownEvent, MouseDownEvent, Pixels, Point, ShapedLine, TextRun, Window, px};
use std::ops::{Range, RangeInclusive};

type Spot = (usize, usize);

/// Whether Shift opens a definition in a new tile. On macOS Option does, which elsewhere is one of the keys
/// that point at a thing for the prompt.
const ASIDE_SHIFT: bool = !cfg!(target_os = "macos");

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

#[derive(Default)]
pub(in crate::viewer) struct CodeInput {
    selection: Option<Selection>,
    pub(super) find: Option<Find>,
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

    /// What is marked of `text`, the line `line` of the tile `id`: what Find found, and what is selected.
    pub(super) fn marks(&self, id: &str, rev: u64, line: usize, text: &str) -> Vec<(Range<usize>, u32)> {
        let selected = self.selection.as_ref().filter(|s| s.id == id && s.rev == rev).and_then(|s| s.range(line, text));
        self.find_in(id, rev).into_iter().flat_map(|find| find.marks(line, text))
            .chain(selected.map(|range| (range, FOUND_CURRENT))).collect()
    }

    /// The lines that the selection in the tile `id` has text of, or that it was pressed on.
    pub(in crate::viewer) fn selected_lines(&self, id: &str) -> Option<RangeInclusive<usize>> {
        let (start, end) = self.selection.as_ref().filter(|s| s.id == id)?.bounds();
        // One that ends before the first letter of a line has none of it.
        let last = if end.1 == 0 && end.0 > start.0 { end.0 - 1 } else { end.0 };
        Some(start.0..=last)
    }

    pub(super) fn find_in(&self, id: &str, rev: u64) -> Option<&Find> {
        self.find.as_ref().filter(|find| find.id == id && find.rev == rev)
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

impl CodeTiles {
    /// The text of a line that was read, counted from 1.
    pub(in crate::viewer) fn line(&self, id: &str, line: usize) -> Option<&str> {
        self.entries.get(id)?.line(line).map(|text| text.as_ref())
    }

    /// Where the rows of `lines` that show are on screen.
    pub(in crate::viewer) fn frame_of(&self, id: &str, layout: Layout, lines: &RangeInclusive<usize>) -> Option<Frame> {
        let entry = self.entries.get(id)?;
        let (_, shown, _) = entry.position(layout.count)?;
        let [top, bottom] = [lines.start() - 1, *lines.end()]
            .map(|line| (entry.between(shown, line as f64) * layout.row()).clamp(0., layout.rows.h));
        (bottom > top).then_some(Frame { y: layout.rows.y + top, h: bottom - top, ..layout.rows })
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
            if event.modifiers.shift && !(ASIDE_SHIFT && event.modifiers.secondary(cx)) {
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
                    self.code_click(id, aim, event.modifiers.alt || event.modifiers.shift, window, cx);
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
            let (id, rev) = (object.id.clone(), object.rev);
            // One line that is selected is what to look for.
            let selected = self.code_selected_text(&id).filter(|text| !text.contains('\n'));
            if self.code_input.find_in(&id, rev).is_none() {
                let first = self.code.entries.get(&id).map_or(1, |entry| entry.shown as usize + 1);
                self.code_input.find = Some(Find::new(id, rev, first));
                self.read_code_find(cx);
            }
            if let Some(find) = &mut self.code_input.find {
                if let Some(text) = selected {
                    find.look_for(text);
                }
                find.replace = !find.query.is_empty();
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
                "enter" if !m.control && !m.platform && !m.alt && !held => self.step_code_find(m.shift, cx),
                "a" if primary && !m.shift => find.replace = !find.query.is_empty(),
                "backspace" if !m.control && !m.platform && !m.alt => self.type_code_find(None),
                _ if !m.control
                    && !m.platform
                    && let Some(text) = typed.key_char.as_deref()
                    && !text.chars().any(char::is_control) =>
                {
                    self.type_code_find(Some(text));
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

}

#[cfg(test)]
mod tests {
    use super::*;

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
                    let mut find = Find::new("obj_code".into(), 1, 1);
                    find.look_for("need".into());
                    viewer.code_input.find = Some(find);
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
                            viewer.code_input.marks("obj_code", 1, 1, "fn main()"),
                            [(0..4, FOUND_CURRENT)],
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
