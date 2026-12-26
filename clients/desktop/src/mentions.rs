//! What of the board an agent is told of: a tile, or a thing in one, as the target that easld takes with
//! a prompt and the words that name it on its chip.

use super::canvas_edit::Selection;
use super::changes_actions::{DiffFile, DiffHunk, Line, Model};
use super::{code_search, composer};
use super::content_links::resolved;
use super::note_markdown::{cell_texts, plain_text};
use easl_desktop::{BoardObject, Frame, Kind, NodeCode, NoteBlock, NoteLines, NotePlace, Scene};
use crate::terminal::Command;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ops::{Range, RangeInclusive};
use unicode_segmentation::UnicodeSegmentation;

/// What the mention of a hunk says that it is in the diff.
const WHOLE_HUNK: &str = "whole hunk";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Mention {
    /// What the host reads of it: a `MentionTarget` of the API.
    pub(super) target: Value,
    /// What the host lists it as.
    pub(super) label: String,
    /// What its chip shows, and more about it there in gray.
    pub(super) name: String,
    pub(super) detail: String,
}

impl Mention {
    /// The object itself.
    pub(super) fn object(id: &str, label: String, detail: String) -> Self {
        Self { target: json!({"kind": "object", "object": id}), name: label.clone(), label, detail }
    }

    /// The tile it is in, or the object that it is.
    pub(super) fn tile(&self) -> &str {
        self.target["object"].as_str().unwrap_or_default()
    }

    pub(super) fn is_object(&self, id: &str) -> bool {
        self.target["kind"] == "object" && self.target["object"] == id
    }

    /// What a menu calls it, if it is a thing in its tile.
    pub(super) fn noun(&self) -> Option<String> {
        let target = &self.target;
        Some(match target["kind"].as_str()? {
            "code" if target["diff"].as_str().is_some_and(|diff| diff.starts_with(WHOLE_HUNK)) => "Hunk".into(),
            "code" if target["lines"]["start"] == target["lines"]["end"] => format!("Line {}", target["lines"]["start"]),
            "code" => format!("Lines {}-{}", target["lines"]["start"], target["lines"]["end"]),
            "note" => match target["block"].as_str()? {
                "item" => "List Item",
                "heading" => "Section",
                "quote" => "Quote",
                "code" => "Code Block",
                "row" => "Table Row",
                _ => "Paragraph",
            }.into(),
            "dom" => "Element".into(),
            "image" => format!("Pixel {}, {}", target["x"], target["y"]),
            "terminal" => match target["part"].as_str() {
                None => "Selected Text",
                Some("command") => "Command",
                Some(_) => "Line",
            }.into(),
            _ => return None,
        })
    }

    /// `lines` of the file that the code tile `tile` shows, in the declaration `symbol`.
    pub(super) fn code(tile: &BoardObject, board_root: &str, lines: &RangeInclusive<usize>, symbol: Option<String>) -> Self {
        let mut mention = Self::file(tile, &code_path(tile, board_root), lines, symbol);
        if let Some(commit) = &tile.code_commit {
            mention.target["commit"] = json!(commit);
        }
        mention
    }

    /// The pixel `x`, `y` of the file that the image tile `tile` shows.
    pub(super) fn pixel(tile: &BoardObject, path: &str, [x, y]: [u32; 2]) -> Self {
        let name = path.rsplit('/').next().unwrap_or(path);
        Self {
            target: json!({"kind": "image", "object": tile.id, "path": path, "x": x, "y": y}),
            label: format!("{path} at ({x}, {y})"),
            name: format!("{name} at ({x}, {y})"),
            detail: String::new(),
        }
    }

    /// A function in the call graph that `tile` shows, or one line of it.
    pub(super) fn node(tile: &BoardObject, code: &NodeCode, line: Option<usize>) -> Self {
        let [start, end] = line.map_or(code.extent, |line| [line, line]);
        Self::file(tile, &code.path, &(start..=end), Some(code.symbol.clone()))
    }

    fn file(tile: &BoardObject, path: &str, lines: &RangeInclusive<usize>, symbol: Option<String>) -> Self {
        let mut target = json!({
            "kind": "code", "object": tile.id, "path": path,
            "lines": {"start": lines.start(), "end": lines.end()},
        });
        if let Some(symbol) = &symbol {
            target["symbol"] = json!(symbol);
        }
        let span = span_name(lines);
        let label = [Some(format!("{path}:{span}")), symbol.clone()].into_iter().flatten().collect::<Vec<_>>().join(" ");
        let name = path.rsplit('/').next().unwrap_or(path);
        Self { target, label, name: format!("{name}:{span}"), detail: symbol.unwrap_or_default() }
    }

    /// `lines` of a hunk of the diff that `tile` shows, counted in the hunk from 0, or without them the whole
    /// hunk. They are on their side of the diff: only what is gone is on the old one.
    pub(super) fn change(tile: &BoardObject, model: &Model, file: &DiffFile, hunk: &DiffHunk, lines: Option<Range<usize>>) -> Self {
        let shown = &hunk.lines[lines.clone().unwrap_or(0..hunk.lines.len())];
        let count = |mark| shown.iter().filter(|line| line.mark == mark).count();
        let (added, removed) = (count(b'+'), count(b'-'));
        let old = if lines.is_some() { removed == shown.len() } else { added == 0 };
        let numbers = |line: &Line| if old { line.old } else { line.new };
        let on_side = |line: &&Line| numbers(line) > 0;
        let span = match lines {
            Some(_) => shown,
            // The hunk without the lines around its changes.
            None => {
                let changed = |line: &Line| line.mark != b' ';
                let (first, last) = (shown.iter().position(changed), shown.iter().rposition(changed));
                first.zip(last).map_or(shown, |(first, last)| &shown[first..=last])
            }
        };
        let start = span.iter().find(on_side).map_or(1, numbers);
        let lines_there = start..=span.iter().rfind(on_side).map_or(start, numbers);
        let what = match lines {
            None => format!("{WHOLE_HUNK} +{added} \u{2212}{removed}"),
            Some(_) => {
                let kind = if added == shown.len() { "added" } else if old { "removed" } else if added + removed == 0 { "context" } else { "changed" };
                format!("{kind} line{}", if shown.len() == 1 { "" } else { "s" })
            }
        };
        let state = model.state(hunk).map(|state| if lines.is_some() { format!(" · {state} hunk") } else { format!(" · {state}") });
        let diff = what + &state.unwrap_or_default();
        let path = file.old_path.as_ref().filter(|_| old).unwrap_or(&file.path);
        let text = |number| hunk.lines.iter().find(|line| numbers(line) == number).map(|line| line.text.as_ref());
        // The hunk has only a few lines around its changes, but git says which function those are in.
        let symbol = symbol(path, &lines_there, text).or_else(|| symbol(path, &(1..=1), |line| (line == 1).then_some(hunk.place.as_ref())));

        let mut mention = Self::file(tile, path, &lines_there, symbol);
        if let Some([base, head]) = &model.ends {
            // The lines of the second of two commits are those that it has, not the working tree's.
            let committed = model.commits.is_some() && !old;
            mention.target["commit"] = json!(if committed { head } else { base });
            if !committed {
                mention.target["side"] = json!("new");
            }
        }
        if old {
            mention.target["side"] = json!("old");
        }
        mention.target["diff"] = json!(diff);
        if old {
            let place = format!("{path}:{}", span_name(&lines_there));
            mention.label.insert_str(place.len(), " (old)");
        }
        Self { detail: diff, ..mention }
    }

    /// An element of the page that `tile` shows.
    pub(super) fn element(tile: &BoardObject, element: &Element) -> Self {
        let Element { selector, text, point, .. } = element;
        let url = match tile.kind {
            Kind::Html if !element.framed => format!("canvas-kit://html/{}", tile.id),
            _ => element.url.clone(),
        };
        let mut target = json!({"kind": "dom", "object": tile.id, "url": url, "selector": selector});
        if !text.is_empty() {
            target["text"] = json!(text);
        }
        if let Some(point) = point {
            target["point"] = json!(point);
        }
        let last = if selector.contains('[') { selector } else { selector.rsplit(" > ").next().unwrap_or(selector) };
        let tag = last.split(|c: char| !c.is_ascii_alphanumeric() && c != '-').next().unwrap_or_default().to_lowercase();
        let quoted = |limit| (!text.is_empty()).then(|| format!("\"{}\"", clip(text, limit)));
        let tag = Some(tag).filter(|tag| !tag.is_empty());
        let pixel = point.as_ref().map(|point| format!("pixel {},{}", point.x, point.y));
        let title = tile.own_title().unwrap_or(tile.kind.as_str());
        let label = [quoted(24), tag.clone(), pixel.clone(), Some(clip(title, 24)), Some(selector.clone())];
        let name = quoted(32).or_else(|| Some([tag?, pixel?].join(" "))).unwrap_or_else(|| clip(last, 32));
        Self { target, label: label.into_iter().flatten().collect::<Vec<_>>().join(" · "), name, detail: title.to_owned() }
    }

    /// Text that is selected in the terminal `tile`.
    pub(super) fn selected(tile: &BoardObject, text: &str) -> Self {
        Self::said(tile, json!({"kind": "terminal", "object": tile.id, "text": text}), text)
    }

    /// The rows of a terminal around the one at `index`, which is marked: what explains an error is mostly
    /// above it.
    pub(super) fn rows(tile: &BoardObject, rows: &[String], index: usize) -> Self {
        const ABOVE: usize = 8;
        const BELOW: usize = 3;
        let has_text = |row: &usize| !rows[*row].trim().is_empty();
        let first = (index.saturating_sub(ABOVE)..index).find(has_text).unwrap_or(index);
        let last = (index + 1..rows.len().min(index + BELOW + 1)).rfind(has_text).unwrap_or(index);
        let text = (first..=last).map(|row| format!("{}{}", if row == index { "> " } else { "  " }, rows[row].trim_end()))
            .collect::<Vec<_>>().join("\n");
        Self::said(tile, json!({"kind": "terminal", "object": tile.id, "text": text, "part": "rows"}), &rows[index])
    }

    fn said(tile: &BoardObject, target: Value, text: &str) -> Self {
        let quoted = |limit| format!("\"{}\"", clip(text.trim(), limit));
        Self { target, label: format!("terminal {}", quoted(28)), name: quoted(36), detail: tile.title().to_owned() }
    }

    /// A finished command of the terminal `tile`, with its output, if it said something.
    pub(super) fn command(tile: &BoardObject, command: &Command, output: &[String]) -> Option<Self> {
        let first = output.iter().position(|line| !line.is_empty())?;
        let last = output.iter().rposition(|line| !line.is_empty())?;
        let took = command.took.as_millis() as u64;
        let mut ran = json!({"durationMs": took});
        if let Some(line) = &command.line {
            ran["command"] = json!(line);
        }
        if let Some(exit) = command.exit {
            ran["exit"] = json!(exit);
        }
        // A command that did well, and soon, says no more of that.
        let failed = command.exit.filter(|exit| *exit != 0);
        let status: String = [
            failed.map(|exit| format!(" · exit {exit}")),
            (took >= 10_000 || failed.is_some() && took >= 1000).then(|| format!(" · {}", duration(took))),
        ].into_iter().flatten().collect();
        let named = |limit| command.line.as_deref().map_or_else(|| "command output".into(), |line| format!("$ {}", clip(line, limit)));
        Some(Self {
            target: json!({"kind": "terminal", "object": tile.id, "text": output[first..=last].join("\n"), "part": "command", "command": ran}),
            label: named(28) + &status,
            name: named(36) + &status,
            detail: tile.title().to_owned(),
        })
    }

    /// The block of the note `note` that is at `place` in its `markdown`, which has `lines`.
    pub(super) fn note(note: &BoardObject, markdown: &str, lines: &NoteLines, place: &NotePlace) -> Self {
        let (kind, noun) = match place.block {
            NoteBlock::Paragraph => ("paragraph", "paragraph"),
            NoteBlock::Item => ("item", "list item"),
            NoteBlock::Heading => ("heading", "section"),
            NoteBlock::Quote => ("quote", "quote"),
            NoteBlock::Code => ("code", "code block"),
            NoteBlock::Row => ("row", "table row"),
        };
        let headings: Vec<_> = place.headings.iter()
            .map(|heading| plain_text(&lines.text(markdown, heading).collect::<Vec<_>>().join("\n")).unwrap_or_default()).collect();
        let text = excerpt(lines.text(markdown, &place.lines));
        let summary = match place.block {
            NoteBlock::Row => cell_texts(&text).join(" · "),
            NoteBlock::Code => text.lines().skip(1).map(str::trim).find(|line| !line.is_empty()).unwrap_or_default().to_owned(),
            _ => plain_text(&text).unwrap_or_else(|| text.lines().next().unwrap_or_default().trim().to_owned()),
        };
        let title = note.own_title().map_or_else(|| Kind::Note.as_str().into(), |title| plain_text(title).unwrap_or_else(|| title.to_owned()));
        let shown = |limit| if summary.is_empty() { noun.to_owned() } else { clip(&summary, limit) };
        Self {
            target: json!({
                "kind": "note", "object": note.id, "block": kind, "headings": headings,
                "lines": {"start": place.lines.start(), "end": place.lines.end()}, "text": text,
            }),
            label: format!("note {} › {}", clip(&title, 14), shown(24)),
            name: shown(36),
            detail: title,
        }
    }
}

/// `objects` together, or the one that there is.
pub(super) fn of(objects: &[&BoardObject]) -> Option<Mention> {
    match objects {
        [] => None,
        [object] => Some(composer::whole(object)),
        _ => {
            let mut objects = objects.to_vec();
            objects.sort_unstable_by(|a, b| {
                a.frame.y.total_cmp(&b.frame.y).then(a.frame.x.total_cmp(&b.frame.x)).then_with(|| a.id.cmp(&b.id))
            });
            Some(together(objects.iter().map(|object| object.id.as_str()).collect(), None))
        }
    }
}

/// What the group `group` holds, under its title.
pub(super) fn group(scene: &Scene, group: &BoardObject) -> Option<Mention> {
    let members: Vec<_> = group.members().iter().map(String::as_str).filter(|id| scene.object(id).is_some()).collect();
    (!members.is_empty()).then(|| together(members, group.own_title().filter(|title| !title.is_empty())))
}

fn together(ids: Vec<&str>, name: Option<&str>) -> Mention {
    let count = format!("{} objects", ids.len());
    let mut target = json!({"kind": "group", "objects": ids});
    let Some(name) = name else {
        return Mention { target, label: count.clone(), name: count, detail: String::new() };
    };
    target["name"] = json!(name);
    Mention { target, label: name.to_owned(), name: clip(name, 36), detail: count }
}

/// What a drawing says with the objects drawn with it, and those: all that is selected, if it is, or a
/// sketch, which is a group of only drawings, or else it alone.
pub(super) fn drawing<'a>(scene: &'a Scene, object: &'a BoardObject, selection: &Selection) -> (Mention, Vec<&'a BoardObject>) {
    let known = |ids: Vec<&'a str>| ids.into_iter().filter_map(|id| scene.object(id)).collect::<Vec<_>>();
    if selection.contains(&object.id) && selection.single().is_none() {
        let mut ids: Vec<_> = scene.objects.iter().map(|object| object.id.as_str()).filter(|id| selection.contains(id)).collect();
        ids.sort_unstable();
        return (together(ids.clone(), None), known(ids));
    }
    let sketch = scene.objects.iter().filter(|group| {
        let members = group.members();
        group.kind == Kind::Group && members.len() > 1 && members.contains(&object.id)
            && members.iter().all(|id| scene.object(id).is_some_and(|member| matches!(member.kind, Kind::Shape | Kind::Arrow)))
    }).min_by(|a, b| (a.frame.w * a.frame.h).total_cmp(&(b.frame.w * b.frame.h)));
    match sketch {
        Some(sketch) => {
            let ids: Vec<_> = sketch.members().iter().map(String::as_str).collect();
            (together(ids.clone(), sketch.own_title().filter(|title| !title.is_empty())), known(ids))
        }
        None => (composer::whole(object), vec![object]),
    }
}

fn duration(ms: u64) -> String {
    let seconds = ms / 1000;
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, 0..10) => format!("{:.1} s", ms as f64 / 1000.),
        (0, 0, seconds) => format!("{seconds} s"),
        (0, minutes, 0) => format!("{minutes} min"),
        (0, minutes, seconds) => format!("{minutes} min {seconds} s"),
        (hours, minutes, _) => format!("{hours} h {minutes} min"),
    }
}

/// An element of a page, as `point_at.js` tells of it.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(super) struct Element {
    selector: String,
    text: String,
    url: String,
    /// It is named in the document of a frame.
    framed: bool,
    #[serde(flatten)]
    pub(super) area: Frame,
    point: Option<Pixel>,
}

/// A place in the pixels of a picture, and how many it has.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
struct Pixel {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

fn span_name(lines: &RangeInclusive<usize>) -> String {
    if lines.start() == lines.end() { lines.start().to_string() } else { format!("{}-{}", lines.start(), lines.end()) }
}

/// The path of a code tile's file as the host reads it: from the board's folder, or whole.
fn code_path(tile: &BoardObject, board_root: &str) -> String {
    let path = tile.own_title().unwrap_or_default();
    let Some(root) = tile.file_root.as_deref().filter(|root| !root.is_empty()) else { return path.to_owned() };
    let whole = resolved(path, &resolved(root, board_root)).into_owned();
    whole.strip_prefix(board_root).and_then(|path| path.strip_prefix('/')).map(str::to_owned).unwrap_or(whole)
}

/// The declaration that `lines` of the file at `path` are in, as far as `text` knows the lines.
pub(super) fn symbol<'a>(path: &str, lines: &RangeInclusive<usize>, text: impl Fn(usize) -> Option<&'a str>) -> Option<String> {
    code_search::enclosing(lines.clone(), code_search::extension(path), text)
}

/// The lines of a block without the indent that all of them have: a mention carries a block, not a chapter.
fn excerpt<'a>(lines: impl Iterator<Item = &'a str> + Clone) -> String {
    const LINES: usize = 40;
    const CHARACTERS: usize = 2000;
    let indent = |line: &str| line.bytes().take_while(|byte| matches!(byte, b' ' | b'\t')).count();
    // The lines can be all of a long note's, but one without an indent settles it.
    let common = lines.clone().filter(|line| !line.trim().is_empty()).map(indent)
        .try_fold(usize::MAX, |common, indent| (indent > 0).then(|| common.min(indent))).unwrap_or(0);
    let mut kept = String::new();
    let mut count = 0;
    for (index, line) in lines.take(LINES).enumerate() {
        let line = &line[common.min(indent(line))..];
        let length = line.graphemes(true).take(CHARACTERS + 1).count();
        if count + length > CHARACTERS {
            if index == 0 {
                kept.extend(line.graphemes(true).take(CHARACTERS - 1));
                kept.push('…');
            }
            break;
        }
        if index > 0 {
            kept.push('\n');
        }
        kept.push_str(line);
        count += length + 1;
    }
    kept
}

/// `text` on one line, cut to `limit` characters.
pub(super) fn clip(text: &str, limit: usize) -> String {
    let flat = |c| if c == '\n' { ' ' } else { c };
    if text.chars().nth(limit).is_none() {
        return text.chars().map(flat).collect();
    }
    text.chars().take(limit - 1).map(flat).chain(['…']).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::note_markdown::heads_table;

    fn scene(objects: Value) -> Scene {
        let snapshot = json!({"board": "brd_a", "root": "/repo", "revision": 1, "objects": objects});
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    fn note(markdown: &str, line: usize) -> Mention {
        let scene = scene(json!([{"id": "obj_a", "type": "note", "rev": 1, "z": 0, "frame": {"x": 0, "y": 0, "w": 9, "h": 9}, "props": {"markdown": markdown}}]));
        let lines = NoteLines::new(markdown, heads_table);
        Mention::note(&scene.objects[0], markdown, &lines, &lines.place(line).unwrap())
    }

    // The note, and what of it is mentioned, are those of easl.app's tests.
    const AUDIT: &str = "# Audit log: shop-api\n\nIntro paragraph that\nwraps onto two lines.\n\n## Leads\n\n1. Session secret fallback\n2. Unescaped og:image\n3. JSON-LD not escaped\n4. Rate limit keyed on IP\n   - behind a proxy: all one key\n   - see server/index.ts:117\n5. CSP allows unsafe-inline\n\n#### Rate limits\n\n> Quoted finding\n> continues\n\n| Lead | Severity |\n| --- | --- |\n| rlKey | Low |\n| seo | Med |\n\n```ts\nconst x = 1\n```\n\n## Fixed\n\nNothing yet.";

    #[test]
    fn a_block_of_a_note_carries_its_markdown_and_the_headings_over_it() {
        let audit = "Audit log: shop-api";
        for (line, block, [start, end], headings, text, label) in [
            (4, "paragraph", [3, 4], vec![audit], "Intro paragraph that\nwraps onto two lines.", "Intro paragraph that wr…"),
            (11, "item", [11, 13], vec![audit, "Leads"],
                "4. Rate limit keyed on IP\n   - behind a proxy: all one key\n   - see server/index.ts:117", "4. Rate limit keyed on …"),
            (12, "item", [12, 12], vec![audit, "Leads"], "- behind a proxy: all one key", "behind a proxy: all one…"),
            (19, "quote", [18, 19], vec![audit, "Leads", "Rate limits"], "> Quoted finding\n> continues", "Quoted finding continues"),
            (22, "row", [21, 21], vec![audit, "Leads", "Rate limits"], "| Lead | Severity |", "Lead · Severity"),
            (23, "row", [23, 23], vec![audit, "Leads", "Rate limits"], "| rlKey | Low |", "rlKey · Low"),
            (27, "code", [26, 28], vec![audit, "Leads", "Rate limits"], "```ts\nconst x = 1\n```", "const x = 1"),
            (32, "paragraph", [32, 32], vec![audit, "Fixed"], "Nothing yet.", "Nothing yet."),
        ] {
            let mention = note(AUDIT, line);
            assert_eq!(mention.target, json!({
                "kind": "note", "object": "obj_a", "block": block, "headings": headings,
                "lines": {"start": start, "end": end}, "text": text,
            }), "line {line}");
            assert_eq!(mention.label, format!("note Audit log: sh… › {label}"));
        }
        let section = note(AUDIT, 6);
        assert_eq!((&section.target["block"], &section.target["lines"]), (&json!("heading"), &json!({"start": 6, "end": 28})));
        assert!(section.target["text"].as_str().unwrap().starts_with("## Leads\n\n1. Session secret fallback"));
        assert_eq!((section.name.as_str(), section.detail.as_str()), ("Leads", audit));
        for line in [2, 5, 99] {
            assert_eq!(NoteLines::new(AUDIT, heads_table).place(line), None, "line {line}");
        }

        let escaped = "# a\\_b\n\n| key | value |\n|---|---|\n| max\\_depth | a \\| b |\n\nUse \\_\\_init\\_\\_ or `x\\_y`.";
        assert_eq!(note(escaped, 5).label, "note a_b › max_depth · a | b");
        assert_eq!(note(escaped, 7).label, "note a_b › Use __init__ or `x\\_y`.");
    }

    #[test]
    fn an_element_of_a_page_leads_with_its_text_and_ends_with_its_selector() {
        let tile = |kind: &str| scene(json!([{
            "id": "obj_a", "type": kind, "rev": 1, "z": 0, "frame": {"x": 0, "y": 0, "w": 9, "h": 9}, "props": {"title": "Blog", "url": "http://localhost:3000/blog"},
        }])).objects.remove(0);
        let element = |selector: &str, text: &str, more: Value| {
            let mut told = json!({
                "selector": selector, "text": text, "url": "http://localhost:3000/blog", "framed": false, "x": 1.5, "y": 2, "w": 3, "h": 4,
            });
            told.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            serde_json::from_value::<Element>(told).unwrap()
        };
        let none = || json!({});
        for (selector, text, label) in [
            ("body > main > div:nth-of-type(2) > strong", "navigation",
                "\"navigation\" · strong · Blog · body > main > div:nth-of-type(2) > strong"),
            ("#discussion_r1 > div > p:nth-of-type(1)", "", "p · Blog · #discussion_r1 > div > p:nth-of-type(1)"),
            ("#submit", "Sign in", "\"Sign in\" · Blog · #submit"),
            ("a[aria-label=\"a > b\"]", "Next", "\"Next\" · a · Blog · a[aria-label=\"a > b\"]"),
        ] {
            assert_eq!(Mention::element(&tile("browser"), &element(selector, text, none())).label, label);
        }
        let buy = Mention::element(&tile("browser"), &element("#buy", "Buy", none()));
        assert_eq!(buy.target, json!({"kind": "dom", "object": "obj_a", "url": "http://localhost:3000/blog", "selector": "#buy", "text": "Buy"}));
        assert_eq!((buy.name.as_str(), buy.detail.as_str()), ("\"Buy\"", "Blog"));

        let point = json!({"x": 12, "y": 7, "w": 640, "h": 480});
        let chart = Mention::element(&tile("html"), &element("body > canvas", "", json!({"point": point})));
        assert_eq!(chart.target, json!({
            "kind": "dom", "object": "obj_a", "url": "canvas-kit://html/obj_a", "selector": "body > canvas", "point": point,
        }));
        assert_eq!(chart.label, "canvas · pixel 12,7 · Blog · body > canvas");
        assert_eq!(chart.name, "canvas pixel 12,7");
        let framed = Mention::element(&tile("html"), &element("p", "x", json!({"framed": true, "url": "https://example.com/"})));
        assert_eq!(framed.target["url"], "https://example.com/");
    }

    #[test]
    fn a_terminal_gives_a_command_its_rows_or_its_selected_text() {
        use std::time::Duration;

        let tile = scene(json!([{"id": "obj_a", "type": "terminal", "rev": 1, "z": 0, "frame": {"x": 0, "y": 0, "w": 9, "h": 9}, "props": {"name": "go"}}]))
            .objects.remove(0);
        let owned = |rows: &[&str]| rows.iter().map(|&row| row.to_owned()).collect::<Vec<_>>();
        let ran = |line: &str, exit, took| Command::ran(line, exit, Duration::from_millis(took));
        let failed = Mention::command(&tile, &ran("go test ./...", 1, 42_000), &owned(&["", "ok 1", "", "FAIL", ""])).unwrap();
        assert_eq!(failed.target, json!({
            "kind": "terminal", "object": "obj_a", "text": "ok 1\n\nFAIL", "part": "command",
            "command": {"command": "go test ./...", "exit": 1, "durationMs": 42_000},
        }));
        assert_eq!((failed.label.as_str(), failed.detail.as_str()), ("$ go test ./... · exit 1 · 42 s", "go"));
        let label = |took, exit| Mention::command(&tile, &ran("make", exit, took), &owned(&["x"])).unwrap().label;
        assert_eq!([label(900, 0), label(182_000, 0), label(900, 2), label(1500, 2)],
            ["$ make", "$ make · 3 min 2 s", "$ make · exit 2", "$ make · exit 2 · 1.5 s"]);
        assert_eq!(Mention::command(&tile, &ran("true", 0, 1), &owned(&[""])), None);

        let screen = owned(&["", "--- FAIL: TestWrap", "    zz_test.go:16: got x", "FAIL", "", ""]);
        let rows = Mention::rows(&tile, &screen, 2);
        assert_eq!(rows.target, json!({
            "kind": "terminal", "object": "obj_a", "text": "  --- FAIL: TestWrap\n>     zz_test.go:16: got x\n  FAIL", "part": "rows",
        }));
        assert_eq!(rows.label, "terminal \"zz_test.go:16: got x\"");
        assert_eq!(Mention::selected(&tile, "got x").target, json!({"kind": "terminal", "object": "obj_a", "text": "got x"}));
    }

    #[test]
    fn a_node_of_a_call_graph_is_its_code_and_a_picture_has_pixels() {
        let node = json!({
            "id": "Sources/Lib/Registry.swift#Registry.replay(on:)", "name": "replay(on:)", "container": "Registry", "kind": "method",
            "path": "Sources/Lib/Registry.swift", "line": 8, "lines": {"start": 8, "end": 10}, "level": 0,
            "excerpt": [{"line": 9, "text": "read(root)"}],
        });
        let graph = json!({"aim": {"kind": "calls", "symbol": "Registry.replay", "direction": "incoming"},
            "nodes": [node], "edges": [], "computedAt": "2026-01-01T00:00:00Z"});
        let tile = |kind: &str, props: Value| json!({
            "id": "obj_a", "type": kind, "rev": 1, "z": 0, "frame": {"x": 0, "y": 0, "w": 900, "h": 600}, "props": props,
        });
        let calls = scene(json!([tile("diagram", json!({
            "kind": "calls", "path": "Sources/Lib/Registry.swift", "symbol": "Registry.replay", "direction": "incoming", "depth": 1, "graph": graph,
        }))]));
        let code = calls.objects[0].graph().unwrap().nodes[0].code.as_ref().unwrap();
        for (line, [start, end], label) in [
            (None, [8, 10], "Sources/Lib/Registry.swift:8-10 Registry.replay(on:)"),
            (Some(9), [9, 9], "Sources/Lib/Registry.swift:9 Registry.replay(on:)"),
        ] {
            let mention = Mention::node(&calls.objects[0], code, line);
            assert_eq!(mention.target, json!({
                "kind": "code", "object": "obj_a", "path": "Sources/Lib/Registry.swift", "lines": {"start": start, "end": end},
                "symbol": "Registry.replay(on:)",
            }));
            assert_eq!(mention.label, label);
        }

        let image = scene(json!([tile("image", json!({"path": "docs/shot.png"}))]));
        let pixel = Mention::pixel(&image.objects[0], "docs/shot.png", [812, 40]);
        assert_eq!(pixel.target, json!({"kind": "image", "object": "obj_a", "path": "docs/shot.png", "x": 812, "y": 40}));
        assert_eq!(pixel.label, "docs/shot.png at (812, 40)");
    }

    #[test]
    fn a_drawing_is_mentioned_with_its_sketch_or_with_what_is_selected() {
        let object = |id: &str, kind: &str, x: f64, props: Value| json!({
            "id": id, "type": kind, "rev": 1, "z": 0, "frame": {"x": x, "y": 0, "w": 50, "h": 50}, "props": props,
        });
        let line = |from: &str, to: &str| json!({"from": {"object": from}, "to": {"object": to}});
        let scene = scene(json!([
            object("obj_box", "shape", 0., json!({"kind": "rect"})), object("obj_pen", "shape", 60., json!({"kind": "text", "text": "hi"})),
            object("obj_note", "note", 120., json!({"markdown": "n"})), object("obj_line", "arrow", 0., line("obj_box", "obj_note")),
            object("obj_sketch", "group", 0., json!({"title": "Sketch", "members": ["obj_box", "obj_pen"]})),
            object("obj_all", "group", 0., json!({"title": "", "members": ["obj_note", "obj_line", "obj_gone"]})),
        ]));
        let at = |id: &str| scene.object(id).unwrap();
        let mut selection = Selection::default();
        let target = |id, selection: &Selection| drawing(&scene, at(id), selection).0.target;
        assert_eq!(target("obj_box", &selection), json!({"kind": "group", "objects": ["obj_box", "obj_pen"], "name": "Sketch"}));
        assert_eq!(target("obj_line", &selection), json!({"kind": "object", "object": "obj_line"}), "its group holds a tile too");
        selection.replace(["obj_note", "obj_box"].into_iter());
        assert_eq!(target("obj_box", &selection), json!({"kind": "group", "objects": ["obj_box", "obj_note"]}));

        let sketch = group(&scene, at("obj_sketch")).unwrap();
        assert_eq!((sketch.label.as_str(), &sketch.target["name"]), ("Sketch", &json!("Sketch")));
        let untitled = group(&scene, at("obj_all")).unwrap();
        assert_eq!(untitled.target, json!({"kind": "group", "objects": ["obj_note", "obj_line"]}));
        assert_eq!(untitled.label, "2 objects");
        assert_eq!(of(&[at("obj_note"), at("obj_pen"), at("obj_box")]).unwrap().target,
            json!({"kind": "group", "objects": ["obj_box", "obj_pen", "obj_note"]}), "in reading order");
    }

    #[test]
    fn a_long_block_is_cut_to_whole_lines() {
        let list = format!("# Big\n\n{}", (1..=60).map(|n| format!("- item {n}")).collect::<Vec<_>>().join("\n"));
        let section = note(&list, 1);
        assert_eq!(section.target["lines"], json!({"start": 1, "end": 62}));
        assert_eq!(section.target["text"].as_str().unwrap().lines().count(), 40);
        let wide = note(&"word ".repeat(1000), 1);
        let text = wide.target["text"].as_str().unwrap();
        assert!(text.chars().count() == 2000 && text.ends_with('…'));
    }

    #[test]
    fn lines_of_code_name_their_file_their_declaration_and_the_commit_they_are_read_at() {
        let tile = |props: Value| scene(json!([{"id": "obj_a", "type": "code", "rev": 1, "z": 0, "frame": {"x": 0, "y": 0, "w": 9, "h": 9}, "props": props}]))
            .objects.remove(0);
        let plain = tile(json!({"path": "src/restore.ts"}));
        let mention = Mention::code(&plain, "/repo", &(2..=3), Some("restoreSnapshot".into()));
        assert_eq!(mention.target, json!({
            "kind": "code", "object": "obj_a", "path": "src/restore.ts", "lines": {"start": 2, "end": 3}, "symbol": "restoreSnapshot",
        }));
        assert_eq!(mention.label, "src/restore.ts:2-3 restoreSnapshot");
        assert_eq!((mention.name.as_str(), mention.detail.as_str()), ("restore.ts:2-3", "restoreSnapshot"));

        for (props, path, commit) in [
            (json!({"path": "a.ts", "pinnedCommit": "1a2b"}), "a.ts", Some("1a2b")),
            (json!({"path": "a.ts", "ref": "topic", "refSha": "3c4d"}), "a.ts", Some("3c4d")),
            (json!({"path": "a.ts", "root": "/other"}), "/other/a.ts", None),
            (json!({"path": "a.ts", "root": "/repo/web"}), "web/a.ts", None),
            (json!({"path": "/etc/hosts"}), "/etc/hosts", None),
        ] {
            let mut expected = json!({"kind": "code", "object": "obj_a", "path": path, "lines": {"start": 7, "end": 7}});
            if let Some(commit) = commit {
                expected["commit"] = json!(commit);
            }
            assert_eq!(Mention::code(&tile(props), "/repo", &(7..=7), None).target, expected);
        }
    }
}
