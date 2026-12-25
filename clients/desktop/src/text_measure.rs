//! `text.measure`: how large text is as this app draws it on a board, so that a tile an agent sizes
//! to its text shows all of it here. The host may hold its boards while it waits, so nothing here
//! asks it anything, and nothing here needs the UI thread.

use super::{CAPTION_HEIGHT, PREVIEW_LINE, chip_width, note_mermaid::Renderer, note_style, note_tiles};
use crate::settings;
use easl_desktop::client_link::{Call, Failure, Reply, Service};
use gpui::{TextRun, TextSystem, WindowTextSystem, px};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// A new note's width.
const NOTE_WIDTH: f64 = 280.;
/// A rectangle's and an ellipse's text.
const LABEL_SIZE: f64 = 13.;
/// A text shape's text at size 1, and its line height.
pub(super) const SHAPE_TEXT: f64 = 20.;
pub(super) const SHAPE_LINE: f64 = 1.2;
/// A code tile's caption, and the room on both sides of it.
const CODE_CAPTION: f64 = 11.5;
const CODE_CAPTION_INSET: f64 = 21.;

pub(super) struct TextMeasure {
    text: Arc<TextSystem>,
    diagrams: Arc<Renderer>,
}

impl TextMeasure {
    pub(super) fn new(text: Arc<TextSystem>) -> Self {
        Self { text, diagrams: Arc::default() }
    }
}

impl Service for TextMeasure {
    fn serves(&self) -> Vec<&'static str> {
        vec!["text.measure"]
    }

    fn call(&self, call: Call, reply: Reply) {
        let (text, diagrams) = (self.text.clone(), self.diagrams.clone());
        smol::unblock(move || {
            reply.finish(call.parse::<Params>().and_then(|params| {
                let text = WindowTextSystem::new(text);
                let sizes = params.items.iter().map(|item| item.size(&text, &diagrams)).collect::<Result<Vec<_>, _>>()?;
                Ok(json!({ "sizes": sizes }))
            }));
        })
        .detach();
    }
}

#[derive(Deserialize)]
struct Params {
    items: Vec<Item>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Item {
    kind: Kind,
    text: String,
    width: Option<f64>,
    text_size: Option<f64>,
    #[serde(rename = "root")]
    _root: Option<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Kind {
    Note,
    Text,
    Label,
    ArrowLabel,
    Caption,
}

impl Item {
    fn size(&self, text: &WindowTextSystem, diagrams: &Renderer) -> Result<Value, Failure> {
        let [w, h] = match self.kind {
            Kind::Note => {
                if reads_files(&self.text) {
                    // The host has the files, and measures the note with them.
                    return Err(Failure::unavailable("a note with file excerpts or images is measured where its files are"));
                }
                note_style::measure(text);
                let width = self.width.unwrap_or(NOTE_WIDTH);
                return Ok(json!({
                    "w": width, "h": note_tiles::fitting_height(&self.text, width, diagrams),
                    // A table's cells wrap: none is ever cut.
                    "tableShortfall": 0,
                }));
            }
            Kind::Text => shape(text, &self.text, self.text_size.unwrap_or(1.), self.width)?,
            Kind::Label => block(text, &self.text, LABEL_SIZE, PREVIEW_LINE, self.width)?,
            Kind::ArrowLabel if self.text.is_empty() => [0., 0.],
            Kind::ArrowLabel => [f64::from(chip_width(&self.text)), CAPTION_HEIGHT],
            Kind::Caption => {
                let line = self.text.replace(['\r', '\n'], " ");
                [block(text, &line, CODE_CAPTION, CAPTION_HEIGHT, None)?[0] + CODE_CAPTION_INSET, CAPTION_HEIGHT]
            }
        };
        Ok(json!({"w": w, "h": h}))
    }
}

/// The size of a text shape at `size` times its natural size, wrapped at `width`.
pub(super) fn shape(system: &WindowTextSystem, text: &str, size: f64, width: Option<f64>) -> Result<[f64; 2], Failure> {
    block(system, text, SHAPE_TEXT * size, SHAPE_TEXT * size * SHAPE_LINE, width)
}

/// Text in lines of `line` px, wrapped at `width`, with a pixel of room on each side so that it
/// never wraps again when it is drawn.
fn block(system: &WindowTextSystem, text: &str, size: f64, line: f64, width: Option<f64>) -> Result<[f64; 2], Failure> {
    let run = TextRun { len: text.len(), font: gpui::font(settings::ui_font()), ..TextRun::default() };
    let wrap = width.map(|width| px(width.max(1.) as f32));
    let shaped = system.shape_text(text.to_owned().into(), px(size as f32), &[run], wrap, None)
        .map_err(|error| Failure::new("internal", error.to_string()))?;
    let widest = shaped.iter().map(|line| f32::from(line.width())).fold(0., f32::max);
    let rows: usize = shaped.iter().map(|line| line.wrap_boundaries().len() + 1).sum();
    Ok([f64::from(widest).ceil() + 2., (rows as f64 * line).ceil() + 2.])
}

/// Whether the note shows a file of its board: an image, or a fence that quotes one.
fn reads_files(markdown: &str) -> bool {
    markdown.contains("![") || markdown.lines().any(|line| {
        let line = line.trim_start_matches([' ', '\t', '>']);
        ["```", "~~~"].iter().find_map(|fence| line.strip_prefix(fence)).is_some_and(|info| {
            info.split_whitespace().any(|token| ["file=", "path=", "symbol="].iter().any(|key| token.starts_with(key)))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_note_that_quotes_or_shows_a_file_is_left_to_the_host() {
        for (markdown, files) in [
            ("# Title\n\n```rust\nlet file=1;\n```", false),
            ("> ```rust file=src/main.rs#L1-4\n> ```", true),
            ("~~~ts symbol=run\n~~~", true),
            ("see ![shot](a.png)", true),
            ("[link](a.png)!", false),
        ] {
            assert_eq!(reads_files(markdown), files, "{markdown}");
        }
    }

    #[test]
    fn an_item_says_which_field_it_does_not_know() {
        let error = serde_json::from_value::<Params>(json!({"items": [{"kind": "note", "text": "", "size": 1}]})).err().unwrap();
        assert!(error.to_string().contains("size"), "{error}");
    }
}
