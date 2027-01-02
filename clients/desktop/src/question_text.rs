//! The text on a question's tile that the user selects with the pointer, to copy it.

use super::canvas_edit::Pointer;
use super::changes_actions::copies;
use super::zoom_text::Shown;
use super::{Viewer, xy};
use crate::clipboard;
use gpui::{Context, KeyDownEvent, MouseDownEvent, Pixels, Point, SharedString, Window, px};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// Which of the texts of a tile, from its top down, and the byte there.
type Spot = (usize, usize);

/// Text, where it was last drawn.
pub(super) type Drawn = (SharedString, Shown);

pub(super) struct Picked {
    tile: String,
    rev: u64,
    from: Spot,
    to: Spot,
    /// The press that it starts with, until the button is let go.
    held: Option<Pointer>,
    /// It is a drag, or whole words, and no click.
    selects: bool,
}

impl Picked {
    /// What is selected of the text `index` of the tile, which has `len` bytes.
    pub(super) fn part(&self, index: usize, len: usize) -> Option<Range<usize>> {
        let (from, to) = (self.from.min(self.to), self.from.max(self.to));
        let start = if index == from.0 { from.1 } else { 0 };
        let end = if index == to.0 { to.1.min(len) } else { len };
        (self.selects && (from.0..=to.0).contains(&index) && start < end).then_some(start..end)
    }

    /// Whether the pointer still holds it.
    pub(super) fn held(&self) -> bool {
        self.held.is_some()
    }

    pub(super) fn key(&self) -> (Spot, Spot, bool) {
        (self.from, self.to, self.selects)
    }
}

/// Which of `texts` is nearest to `at`, and the byte there.
fn nearest(texts: &[Drawn], at: Point<Pixels>) -> Option<Spot> {
    let away = |shown: &Shown| shown.bounds().map(|bounds| (bounds.top() - at.y).max(at.y - bounds.bottom()).max(px(0.)));
    let (index, (text, shown), _) = texts.iter().enumerate().filter_map(|(index, drawn)| Some((index, drawn, away(&drawn.1)?)))
        .min_by(|one, other| f32::from(one.2).total_cmp(&f32::from(other.2)))?;
    Some((index, text.floor_char_boundary(shown.nearest(at, text.len())?)))
}

impl Viewer {
    /// What is selected on the tile `id`, which is at `rev`.
    pub(super) fn picked_on(&self, id: &str, rev: u64) -> Option<&Picked> {
        self.questions.picked.as_ref().filter(|picked| picked.tile == id && picked.rev == rev)
    }

    /// The press that goes on selects text, and is no click on what it began on.
    pub(super) fn selects_words(&self) -> bool {
        self.questions.picked.as_ref().is_some_and(|picked| picked.selects)
    }

    /// The text selected on the question's tile `id`.
    pub(super) fn question_selected_text(&self, id: &str) -> Option<String> {
        let picked = self.picked_on(id, self.scene.as_ref()?.object(id)?.rev)?;
        let texts = self.questions.texts.borrow();
        let parts: Vec<_> = texts.get(id)?.iter().enumerate()
            .filter_map(|(index, (text, _))| text.get(picked.part(index, text.len())?)).collect();
        (!parts.is_empty()).then(|| parts.join("\n"))
    }

    /// A press on the text of a question's tile, from which a drag selects it, as on a note. A second click
    /// selects a word if there are `words` to click, and a third all of the text: whether it was one.
    pub(super) fn question_press(&mut self, event: &MouseDownEvent, words: bool, window: &Window, cx: &mut Context<Self>) -> bool {
        if self.questions.picked.take().is_some_and(|picked| picked.selects) {
            cx.notify();
        }
        if event.modifiers.shift || self.selection.len() > 1 {
            return false;
        }
        let texts = self.questions.texts.borrow();
        let on = |(_, shown): &Drawn| shown.bounds().is_some_and(|bounds| bounds.contains(&event.position));
        let Some((tile, texts)) = texts.iter().find(|(id, texts)| {
            texts.iter().any(on) && self.questions.shows(id, event.position) && self.content_hit(id, event.position, window)
        }) else { return false };
        let Some((rev, spot)) = self.scene.as_ref().and_then(|scene| scene.object(tile)).map(|object| object.rev).zip(nearest(texts, event.position))
        else { return false };
        let text = &texts[spot.0].0;
        let word = match event.click_count {
            _ if !words => None,
            2 => text.split_word_bound_indices().map(|(at, word)| at..at + word.len()).find(|word| word.contains(&spot.1)),
            3 => Some(0..text.len()),
            _ => None,
        };
        let selects = word.is_some();
        let word = word.unwrap_or(spot.1..spot.1);
        let (from, to) = ((spot.0, word.start), (spot.0, word.end));
        self.questions.picked = Some(Picked {
            tile: tile.clone(), rev, from, to, held: (!selects).then(|| Pointer::new(xy(event.position))), selects,
        });
        if selects {
            cx.notify();
        }
        selects
    }

    /// Follows that press until the button is let go. Whether it selects text.
    pub(super) fn question_drag(&mut self, at: Point<Pixels>, down: bool, cx: &mut Context<Self>) -> bool {
        let Some(picked) = &mut self.questions.picked else { return false };
        let Some(press) = &mut picked.held else { return false };
        let begins = press.motion(xy(at)) && !std::mem::replace(&mut picked.selects, true);
        if !down {
            picked.held = None;
        }
        if !picked.selects {
            // It is a click.
            if !down {
                self.questions.picked = None;
            }
            return down;
        }
        let spot = self.questions.texts.borrow().get(&picked.tile).and_then(|texts| nearest(texts, at));
        if begins {
            // It moves no tile.
            self.drag = None;
            self.selection.select(&picked.tile);
        }
        if let Some(to) = spot.filter(|to| *to != picked.to) {
            picked.to = to;
        }
        if begins {
            self.edits.stroke_notice = None;
            self.acknowledge_selection(false, cx);
        }
        cx.notify();
        true
    }

    /// A key for the text that is selected on a question's tile: it copies that, or lets it go.
    pub(super) fn question_text_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let Some(picked) = self.questions.picked.as_ref().filter(|picked| picked.selects) else { return false };
        if copies(event) {
            let Some(text) = self.question_selected_text(&picked.tile) else { return false };
            clipboard::write(cx, text).detach();
        } else if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
            self.questions.picked = None;
            cx.notify();
        } else {
            return false;
        }
        cx.stop_propagation();
        true
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::tests::with_keyboard_board;
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, Pixels, Point, point, px};
    use serde_json::json;

    #[test]
    fn a_drag_over_an_open_question_selects_its_text_and_picks_nothing_where_a_click_does() {
        with_keyboard_board(json!([{
            "id": "obj_ask", "type": "question", "rev": 1, "z": 0,
            "frame": {"x": 20, "y": 80, "w": 420, "h": 300},
            "props": {"question": "Ship it?", "options": [
                {"id": "some", "label": "10% first", "why": "Rolls back in a minute"},
                {"id": "all", "label": "Everyone", "why": "No second deploy"},
            ]},
        }]), |cx, handle| {
            let window: gpui::AnyWindowHandle = handle.into();
            let draw = |cx: &mut gpui::App| window.update(cx, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
            draw(cx);
            handle.update(cx, |viewer, _, _| {
                let (answers, _requests) = easl_desktop::answer_channel();
                viewer.answers = Some(answers);
            }).unwrap();
            draw(cx);
            // The character `byte` of the text `index`, from the tile's top down.
            let at = |cx: &mut gpui::App, index: usize, byte: usize| handle.update(cx, |viewer, _, _| {
                viewer.questions.texts.borrow()["obj_ask"][index].1.position(byte).unwrap() + point(px(1.), px(4.))
            }).unwrap();
            let press = |cx: &mut gpui::App, from: Point<Pixels>, to: Point<Pixels>, click_count: usize| {
                let (button, modifiers) = (MouseButton::Left, Modifiers::default());
                let halfway = from + (to - from) * 0.5;
                for event in [
                    PlatformInput::MouseDown(MouseDownEvent { button, position: from, modifiers, click_count, first_mouse: false }),
                    PlatformInput::MouseMove(MouseMoveEvent { position: halfway, pressed_button: Some(button), modifiers }),
                    PlatformInput::MouseMove(MouseMoveEvent { position: to, pressed_button: Some(button), modifiers }),
                    PlatformInput::MouseUp(MouseUpEvent { button, position: to, modifiers, click_count }),
                ] {
                    window.update(cx, |_, window, cx| window.dispatch_event(event, cx)).unwrap();
                    draw(cx);
                }
            };
            let state = |cx: &mut gpui::App| handle.update(cx, |viewer, _, _| {
                let scene = viewer.scene.as_ref().unwrap();
                let picked = viewer.answering.draft("obj_ask").and_then(|draft| draft.picked(&scene.asks[0]));
                let frame = scene.objects[0].frame;
                (viewer.question_selected_text("obj_ask"), picked, [frame.x, frame.y])
            }).unwrap();
            let still = [20., 80.];

            let [question, label, why] = [(0, 5), (1, 3), (4, 9)].map(|(index, byte)| at(cx, index, byte));
            press(cx, question, why, 1);
            let all = "it?\n10% first\nRolls back in a minute\nEveryone\nNo second";
            assert_eq!(state(cx), (Some(all.into()), None, still));
            // From an option up, whose click it would be.
            press(cx, label, question, 1);
            assert_eq!(state(cx), (Some("it?\n10%".into()), None, still));
            press(cx, label, label, 1);
            assert_eq!(state(cx), (None, Some(0), still));
            press(cx, question, question, 2);
            assert_eq!(state(cx).0.as_deref(), Some("it"));
        });
    }
}
