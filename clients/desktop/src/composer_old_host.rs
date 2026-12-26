//! Mentions as text for a host that cannot write them: an older easld, or easl.app. It is what this app
//! wrote before the host did, so it is of whole tiles only.

use super::{MENTION_CONTEXT_TOO_LARGE, MENTION_UNREADABLE, Staged};
use crate::answering::NOTE_BYTES;
use easl_desktop::{Kind, Scene};
use std::fmt::Write;

/// The IDs of what a mention is of.
pub(super) enum Tiles {
    One(String),
    /// Several, which can have a name together.
    Group(Option<String>, Vec<String>),
}

/// What each of `tokens` is of, or None if one is of a part of a tile.
pub(super) fn whole_tiles(tokens: &[Staged]) -> Option<Vec<Tiles>> {
    tokens.iter().map(|token| {
        let target = &token.mention.target;
        let text = |key: &str| target[key].as_str().map(str::to_owned);
        match target["kind"].as_str()? {
            "object" => text("object").map(Tiles::One),
            "group" => {
                let ids = target["objects"].as_array()?.iter().filter_map(|id| id.as_str().map(str::to_owned));
                Some(Tiles::Group(text("name"), ids.collect()))
            }
            _ => None,
        }
    }).collect()
}

/// A note that the board lists only the start of, and the text over what it says.
struct Unread {
    over: String,
    id: String,
    indent: &'static str,
}

/// The text of mentions, but for the notes that are still to be read.
pub(super) struct Block {
    notes: Vec<Unread>,
    rest: String,
    terminal: bool,
    other: bool,
}

impl Block {
    /// What the terminal `caller` is told of `mentioned`, which are on the board `scene`.
    pub(super) fn new(mentioned: &[Tiles], scene: &Scene, root: &str, caller: &str) -> Self {
        let rest = format!("<canvas-mentions board=\"{}\" root=\"{}\">\n", attr(&scene.board), attr(root));
        let mut block = Self { notes: Vec::new(), rest, terminal: false, other: false };
        for (number, tiles) in (1..).zip(mentioned) {
            let _ = write!(block.rest, "[{number}] ");
            match tiles {
                Tiles::One(id) => block.tile(scene, id, caller, "    "),
                Tiles::Group(name, ids) => {
                    let name = name.as_ref().map(|name| format!("\"{}\" ", attr(name))).unwrap_or_default();
                    let _ = writeln!(block.rest, "group {name}of {} objects", ids.len());
                    for id in ids {
                        block.rest.push_str("    - ");
                        block.tile(scene, id, caller, "      ");
                    }
                }
            }
        }
        if block.other {
            block.rest.push_str("Read more with the easl SDK or CLI: easl get <id> --as graph; look with easl render <id>\n");
        }
        if block.terminal {
            block.rest.push_str("Read more of a terminal: easl agent.read --target <id> (--block -1: its last command's output, -2 the one before)\n");
        }
        block.rest.push_str("</canvas-mentions>");
        block
    }

    fn tile(&mut self, scene: &Scene, id: &str, caller: &str, indent: &'static str) {
        let Some(object) = scene.object(id) else {
            let _ = writeln!(self.rest, "object {id} (deleted)");
            return;
        };
        let _ = write!(self.rest, "{} {id}", object.kind.as_str());
        if let Some(title) = object.own_title().filter(|title| !title.is_empty()) {
            let _ = write!(self.rest, " \"{}\"", attr(title));
        }
        let terminal = object.kind == Kind::Terminal;
        self.rest.push_str(if terminal && id == caller { " (your terminal)\n" } else { "\n" });
        self.terminal |= terminal;
        self.other |= !terminal;
        if object.listed_start() {
            self.notes.push(Unread { over: std::mem::take(&mut self.rest), id: id.to_owned(), indent });
        } else if let Some(text) = object.full_text().or_else(|| object.preview()) {
            excerpt(&mut self.rest, id, text, indent);
        }
    }

    /// All of it. `read` gives the Markdown of the note with an ID.
    pub(super) async fn text<F>(self, read: impl Fn(String) -> F) -> Result<String, &'static str>
    where
        F: Future<Output = Option<String>>,
    {
        let mut text = String::new();
        for Unread { over, id, indent } in self.notes {
            text.push_str(&over);
            let markdown = read(id.clone()).await.ok_or(MENTION_UNREADABLE)?;
            excerpt(&mut text, &id, &markdown, indent);
            if text.len() > NOTE_BYTES {
                return Err(MENTION_CONTEXT_TOO_LARGE);
            }
        }
        text.push_str(&self.rest);
        if text.len() > NOTE_BYTES { Err(MENTION_CONTEXT_TOO_LARGE) } else { Ok(text) }
    }
}

/// Adds the first lines of `text`, which the tile `id` says, to `out`, and how many more there are.
fn excerpt(out: &mut String, id: &str, text: &str, indent: &str) {
    const LINES: usize = 80;
    const CHARACTERS: usize = 4000;
    let (mut shown, mut left) = (0, CHARACTERS);
    for line in text.lines().take(LINES) {
        let characters = line.chars().take(left + 1).count();
        if characters > left {
            break;
        }
        let _ = writeln!(out, "{indent}{line}");
        shown += 1;
        left -= characters;
    }
    let more = text.lines().skip(shown).count();
    if more > 0 {
        let _ = writeln!(out, "{indent}… {more} more lines (easl get {id})");
    }
}

/// `value` as it can stand between quotes, on one line.
fn attr(value: &str) -> String {
    value.chars().map(|ch| match ch {
        '"' => '\'',
        '\n' | '\r' => ' ',
        other => other,
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{Mention, json, whole};

    fn staged(mentions: Vec<Mention>) -> Vec<Staged> {
        mentions.into_iter().map(|mention| Staged {
            id: String::new(), order: 0, mention, staged_at: String::new(), edited: false,
        }).collect()
    }

    #[test]
    fn an_older_host_gets_whole_tiles_as_text_with_the_long_notes_read_whole() {
        let long = "word ".repeat(100) + "\nlast";
        let object = |id: &str, kind: &str, props| json!({
            "id": id, "type": kind, "rev": 1, "z": 0, "frame": {"x": 0, "y": 0, "w": 9, "h": 9}, "props": props,
        });
        let snapshot = json!({"board": "brd_a", "root": "/repo", "revision": 1, "objects": [
            object("obj_t", "terminal", json!({"title": "zsh"})),
            object("obj_s", "note", json!({"title": "Say \"hi\"", "markdown": "one\ntwo"})),
            object("obj_l", "note", json!({"title": "Long", "markdown": long.chars().take(400).chain(['…']).collect::<String>()})),
        ]});
        let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let mut gone = whole(scene.object("obj_s").unwrap());
        gone.target["object"] = json!("obj_gone");
        let two = crate::viewer::mentions::of(&[scene.object("obj_l").unwrap(), scene.object("obj_s").unwrap()]).unwrap();
        let tokens = staged(vec![whole(scene.object("obj_t").unwrap()), gone, two]);
        let block = Block::new(&whole_tiles(&tokens).unwrap(), &scene, "/repo", "obj_t");
        let text = smol::block_on(block.text(|id| {
            assert_eq!(id, "obj_l");
            std::future::ready(Some(long.clone()))
        })).unwrap();
        let words = "word ".repeat(100);
        assert_eq!(text, format!(
            "<canvas-mentions board=\"brd_a\" root=\"/repo\">\n\
             [1] terminal obj_t \"zsh\" (your terminal)\n\
             [2] object obj_gone (deleted)\n\
             [3] group of 2 objects\n    - note obj_l \"Long\"\n      {words}\n      last\n    - note obj_s \"Say 'hi'\"\n      one\n      two\n\
             Read more with the easl SDK or CLI: easl get <id> --as graph; look with easl render <id>\n\
             Read more of a terminal: easl agent.read --target <id> (--block -1: its last command's output, -2 the one before)\n\
             </canvas-mentions>"
        ));

        let mut line = whole(scene.object("obj_s").unwrap());
        line.target = json!({"kind": "note", "object": "obj_s", "text": "one"});
        assert!(whole_tiles(&staged(vec![line])).is_none());
    }
}
