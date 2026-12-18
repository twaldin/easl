use super::{CanvasHit, Tool, Viewer, center, xy};
use easl_desktop::{BoardObject, CodeRef, EditAction, Frame, Kind};
use gpui::{Context, Pixels, Point, Window};
use std::borrow::Cow;

fn web(target: &str) -> bool {
    target
        .strip_prefix("https://")
        .or_else(|| target.strip_prefix("http://"))
        .is_some_and(|host| !host.is_empty() && !host.contains(char::is_whitespace))
}

pub(super) fn file_line(target: &str) -> Option<(&str, usize)> {
    let (mut path, n) = target.rsplit_once(':')?;
    let mut line = n.parse::<usize>().ok()?;
    if let Some((file, n)) = path.rsplit_once(':')
        && let Ok(n) = n.parse::<usize>()
    {
        path = file;
        line = n;
    }
    (line > 0
        && !web(path)
        && !path.is_empty()
        && !path.contains(['\0', '\n', '\r'])
        && (path.contains(['/', '\\', '.']) || path.starts_with(|c: char| c.is_ascii_uppercase())))
    .then_some((path, line))
}

/// Links in plain terminal or note text. Leave sentence punctuation and enclosing markup out.
pub(super) fn links(text: &str, code: bool) -> impl Iterator<Item = &str> {
    let boundary = |c: char| c.is_whitespace() || matches!(c, '<' | '>');
    let (code_text, plain_text) = if code { (text, "") } else { ("", text) };
    let code = code_text.split(boundary)
        .filter(|word| word.contains(':')).flat_map(code_words).filter_map(code_link);
    let plain = plain_text.split(move |c| boundary(c) || matches!(c, '"' | '\'' | '`'))
        .filter_map(|word| {
            if !word.contains(':') {
                return None;
            }
            let word = word.trim_start_matches(['(', '[', '{', '*', '~']);
            let mut target = word.trim_end_matches(['.', ',', ';', '!', '*', '~']);
            if target.ends_with([')', ']', '}']) {
                let mut excess = [0i32; 3];
                for byte in target.bytes() {
                    match byte {
                        b'(' => excess[0] -= 1,
                        b')' => excess[0] += 1,
                        b'[' => excess[1] -= 1,
                        b']' => excess[1] += 1,
                        b'{' => excess[2] -= 1,
                        b'}' => excess[2] += 1,
                        _ => {}
                    }
                }
                while let Some(index) = match target.as_bytes().last() {
                    Some(b')') => Some(0),
                    Some(b']') => Some(1),
                    Some(b'}') => Some(2),
                    _ => None,
                } {
                    if excess[index] <= 0 {
                        break;
                    }
                    excess[index] -= 1;
                    target = &target[..target.len() - 1];
                }
            }
            target = target.trim_end_matches(['.', ',', ';', '!', ':']);
            (web(target) || file_line(target).is_some()).then_some(target)
        });
    code.chain(plain)
}

fn code_words(mut word: &str) -> impl Iterator<Item = &str> {
    let mut quoted = None;
    std::iter::from_fn(move || {
        if let Some(body) = quoted.take() {
            return Some(body);
        }
        if word.is_empty() {
            return None;
        }
        let mut opening = None;
        let mut inside_path = None;
        for (i, byte) in word.bytes().enumerate() {
            if !matches!(byte, b'\'' | b'"' | b'`') {
                continue;
            }
            if let Some((start, quote)) = opening {
                if byte == quote {
                    let body = &word[start + 1..i];
                    let tail = word[i + 1..].trim_start_matches([')', ']', '}']);
                    let prefix = &word[..start];
                    let column = tail.strip_prefix(':').is_some_and(|n| {
                        n.trim_end_matches(['.', ',', ';', '!', '*', '~', ')', ']', '}'])
                            .parse::<usize>().is_ok()
                    }) && code_link(body).is_some();
                    let separator = tail.strip_prefix([',', ';']).is_some_and(|next|
                        next.starts_with(['\'', '"', '`'])
                            || body.trim_end_matches(|c: char| c.is_ascii_digit()).ends_with(':'));
                    if tail.trim_start_matches(['.', ',', ';', '!', '*', '~']).is_empty() || column || separator {
                        if *inside_path.get_or_insert_with(|| quote_in_code_path(word, start)) {
                            continue;
                        }
                        quoted = Some(body);
                        word = &word[i + 1..];
                        return Some(prefix);
                    }
                }
            } else if i == 0 || code_quote_prefix(word.as_bytes()[i - 1]) {
                opening = Some((i, byte));
            }
        }
        Some(std::mem::take(&mut word))
    })
}

fn code_quote_prefix(byte: u8) -> bool {
    matches!(byte, b'(' | b'[' | b'{' | b'=' | b',' | b';')
}

fn unquoted_code_bytes(text: &str) -> impl Iterator<Item = u8> + '_ {
    let mut previous = None;
    let mut quote = None;
    text.bytes().filter(move |&byte| {
        let can_open = previous.replace(byte).is_none_or(code_quote_prefix);
        if let Some(close) = quote {
            if byte == close {
                quote = None;
            }
            false
        } else if matches!(byte, b'\'' | b'"' | b'`') && can_open {
            quote = Some(byte);
            false
        } else {
            true
        }
    })
}

fn quote_in_code_path(word: &str, quote: usize) -> bool {
    let Some(target) = code_link(word) else { return false; };
    let start = target.as_ptr() as usize - word.as_ptr() as usize;
    if start >= quote || ends_with_code_separator(&word[start..quote]) {
        return false;
    }
    !quoted_code_wrapper(file_line(target).unwrap().0)
}

fn ends_with_code_separator(prefix: &str) -> bool {
    // An identifier can introduce a quoted value; `=` in a path is filename punctuation.
    if let Some(name) = prefix.strip_suffix('=') {
        return name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    }
    if !prefix.ends_with([',', ';']) {
        return false;
    }
    let mut depth = 0usize;
    for byte in unquoted_code_bytes(prefix) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    depth == 0
}

fn enclosing_code_pair(path: &str) -> Option<&str> {
    let (open, close) = match *path.as_bytes().first()? {
        b'(' => (b'(', b')'),
        b'[' => (b'[', b']'),
        b'{' => (b'{', b'}'),
        _ => return None,
    };
    let inner = path[1..].strip_suffix(close as char)?;
    let mut depth = 0usize;
    for byte in unquoted_code_bytes(inner) {
        if byte == open {
            depth += 1;
        } else if byte == close {
            depth = depth.checked_sub(1)?;
        }
    }
    (depth == 0).then_some(inner)
}

fn quoted_code_wrapper(mut path: &str) -> bool {
    while let Some(inner) = enclosing_code_pair(path) {
        path = inner;
    }
    while let Some(quote) = path.chars().next().filter(|c| matches!(c, '\'' | '"' | '`')) {
        if path[1..].ends_with(quote) {
            return true;
        }
        let Some(rest) = path[1..].match_indices(quote).find_map(|(i, _)| {
            path[i + 2..].strip_prefix([',', ';']).filter(|next| next.starts_with(['\'', '"', '`']))
        }) else { return false; };
        path = rest;
    }
    false
}

fn code_link(word: &str) -> Option<&str> {
    let word = word.trim_end_matches(['.', ',', ';', '!', '*', '~']);
    let target = word.trim_end_matches([')', ']', '}']);
    let closing = &word[target.len()..];
    let target = target.trim_end_matches(['.', ',', ';', '!', ':']);
    let (prefix, _) = target.rsplit_once(':')?;

    // Only an opener paired with a closer after the line number can be wrapper syntax.
    let mut before = prefix.bytes().enumerate().rev();
    let mut start = None;
    for close in closing.bytes() {
        let open = match close {
            b')' => b'(',
            b']' => b'[',
            _ => b'{',
        };
        let mut depth = 0;
        loop {
            let (i, byte) = before.next()?;
            if byte == close {
                depth += 1;
            } else if byte == open {
                if depth == 0 {
                    start.get_or_insert(i + 1);
                    break;
                }
                depth -= 1;
            }
        }
    }
    let target = &target[start.unwrap_or(0)..];
    file_line(target).is_some_and(|(path, _)| !path.contains("::")).then_some(target)
}

pub(super) fn link_at(text: &str, byte: usize) -> Option<&str> {
    links(text, false).find(|target| {
        let start = target.as_ptr() as usize - text.as_ptr() as usize;
        (start..start + target.len()).contains(&byte)
    })
}

// These are paths on the board host, not necessarily on the client's OS.
fn absolute(path: &str) -> bool {
    path.starts_with(['/', '\\'])
        || matches!(path.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
}

fn resolved<'a>(path: &'a str, root: &str) -> Cow<'a, str> {
    if absolute(path) || root.is_empty() {
        path.into()
    } else {
        format!("{}/{path}", root.trim_end_matches(['/', '\\'])).into()
    }
}

fn normalized(path: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    for part in path
        .split(['/', '\\'])
        .filter(|part| !matches!(*part, "" | "."))
    {
        if part != ".." || parts.last().is_none_or(|last| *last == "..") {
            parts.push(part);
        } else {
            parts.pop();
        }
    }
    parts
}

enum Origin<'a> {
    Directory(Option<&'a str>),
    Note(&'a str),
}

fn note_destination<'a>(
    note: Option<&'a BoardObject>,
    path: &'a str,
    board_root: &str,
) -> (Cow<'a, str>, Option<&'a CodeRef>) {
    if let Some(reference) = note.and_then(|note| note.note_ref.as_ref()) {
        return (path.into(), Some(reference));
    }
    let root = note.and_then(|note| note.file_root.as_deref()).filter(|root| !root.is_empty());
    let root = root.map_or(Cow::Borrowed(board_root), |root| resolved(root, board_root));
    (resolved(path, &root), None)
}

impl Viewer {
    pub(super) fn content_hit(&self, id: &str, at: Point<Pixels>, window: &Window) -> bool {
        let at = xy(at);
        self.tool == Tool::Select
            && !self.space_down
            && self.drag.is_none()
            && !self.drawer
            && self.open_menu.is_none()
            && self.viewport(window).contains(at)
            && !self.dialogs().into_iter().any(|open| open)
            && self
                .scene
                .as_ref()
                .and_then(|scene| {
                    Self::object_at(
                        scene,
                        self.camera,
                        CanvasHit::Select {
                            shapes: self.edit_scene().is_some(),
                        },
                        self.edits.preview(),
                        at,
                    )
                })
                .is_some_and(|object| object.id == id)
    }

    pub(super) fn open_content_link(
        &mut self,
        target: &str,
        root: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.follow_content_link(target, Origin::Directory(root), window, cx);
    }

    pub(super) fn open_note_content_link(
        &mut self,
        source: &str,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.follow_content_link(target, Origin::Note(source), window, cx);
    }

    fn follow_content_link(
        &mut self,
        target: &str,
        origin: Origin<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if web(target) {
            cx.open_url(target);
        } else if let Some((path, line)) = file_line(target) {
            self.jump_code(path, line, origin, window, cx);
        }
    }

    pub(super) fn open_code_at(
        &mut self,
        path: &str,
        line: usize,
        root: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump_code(path, line, Origin::Directory(root), window, cx);
    }

    fn jump_code(
        &mut self,
        path: &str,
        line: usize,
        origin: Origin<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scene) = self.edit_scene() else {
            return;
        };
        let (destination, reference) = match origin {
            Origin::Directory(root) => {
                let root = root.filter(|root| !root.is_empty()).unwrap_or(&scene.root);
                (resolved(path, root), None)
            }
            Origin::Note(id) => note_destination(scene.object(id), path, &scene.root),
        };
        let wanted = reference.is_none().then(|| normalized(&destination));
        let existing = scene.on_board().find_map(|object| {
            let wanted = wanted.as_ref()?;
            if object.kind != Kind::Code || !object.live_code_source || object.archived() {
                return None;
            }
            let file = resolved(
                object.title(),
                object.file_root.as_deref().unwrap_or(&scene.root),
            );
            if &normalized(&file) != wanted {
                return None;
            }
            Some((object.id.clone(), object.drawable_frame()?))
        });
        let epoch = scene.epoch;
        if let Some((id, frame)) = existing {
            self.release_composer();
            self.show_link_target(&id, frame, window);
            self.code.jump(&id, line);
            self.keyboard.focus(window, cx);
        } else if !self.edits.busy() {
            let path = destination.into_owned();
            let reference = reference.cloned();
            let viewport = self.viewport(window);
            let [x, y] = self.camera.world(center(viewport));
            let frame = Frame {
                x: x - 300.,
                y: y - 190.,
                w: 600.,
                h: 380.,
            };
            self.leave_tile(window, cx);
            let edit = self
                .edits
                .author(epoch, EditAction::CreateCode { frame, path, line, reference });
            self.send_edit(edit);
        }
        cx.notify();
    }
}

#[cfg(test)]
pub(super) const CODE_LINK_CASES: &[(&str, &[(&str, &str, usize)])] = {
    const LIB: &[(&str, &str, usize)] = &[("src/lib.rs:7", "src/lib.rs", 7)];
    const ONEIL: &[(&str, &str, usize)] = &[("src/O'Neil.rs:7", "src/O'Neil.rs", 7)];
    const ROOT_PAIR: &[(&str, &str, usize)] = &[("a.rs:1", "a.rs", 1), ("b.rs:2", "b.rs", 2)];
    const SRC_PAIR: &[(&str, &str, usize)] = &[("src/a.rs:1", "src/a.rs", 1), ("src/b.rs:2", "src/b.rs", 2)];
    &[
        ("['old','new'].rs:7", &[("['old','new'].rs:7", "['old','new'].rs", 7)]),
        ("['old.rs:1','new'].rs:7", &[("['old.rs:1','new'].rs:7", "['old.rs:1','new'].rs", 7)]),
        ("['old.rs:1'].rs:7", &[("['old.rs:1'].rs:7", "['old.rs:1'].rs", 7)]),
        ("[a]['old.rs:1']:42", &[("[a]['old.rs:1']:42", "[a]['old.rs:1']", 42)]),
        ("src/schema['old.rs:1']:42", &[("src/schema['old.rs:1']:42", "src/schema['old.rs:1']", 42)]),
        ("src/schema['old','new'].rs:7", &[("src/schema['old','new'].rs:7", "src/schema['old','new'].rs", 7)]),
        ("src/O'Neil.rs:7", ONEIL),
        (r#""src/O'Neil.rs:7""#, ONEIL),
        ("'src/O'Neil.rs:7'", ONEIL),
        ("'src/bar.rs:7'", &[("src/bar.rs:7", "src/bar.rs", 7)]),
        (r#""src/bar.rs:7""#, &[("src/bar.rs:7", "src/bar.rs", 7)]),
        (r#""src/lib.rs:7":42"#, LIB),
        (r#"["src/lib.rs:7"]:42"#, LIB),
        (r#"["src/lib].rs:7"]:42"#, &[("src/lib].rs:7", "src/lib].rs", 7)]),
        (r#"("src/lib.rs:7"):42"#, LIB),
        (r#"{"src/lib.rs:7"}:42"#, LIB),
        (r#"(["src/lib.rs:7"]):42"#, LIB),
        ("['src/lib.rs:7']:42", LIB),
        ("[`src/lib.rs:7`]:42", LIB),
        ("[src/lib.rs:7]", LIB),
        (r#"["a.rs:1","b.rs:2"]"#, ROOT_PAIR),
        (r#"["a.rs:1","b.rs:2"]:42"#, ROOT_PAIR),
        (r#"["a.rs:1",'b.rs:2']:42"#, ROOT_PAIR),
        (r#"src/a.rs:1,"src/b.rs:2""#, SRC_PAIR),
        (r#"src/a.rs:1,"src/b.rs:2":42"#, SRC_PAIR),
        (r#"src/a.rs:1;"src/b.rs:2":42"#, SRC_PAIR),
    ]
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_exclude_wrappers_and_keep_url_parentheses_and_column() {
        let text = "(src/tile.rs:32:9) [https://example.org/Foo_(bar)]. `bad.rs:0`";
        assert_eq!(
            links(text, false).collect::<Vec<_>>(),
            ["src/tile.rs:32:9", "https://example.org/Foo_(bar)"]
        );
        assert_eq!(
            file_line(link_at(text, 6).unwrap()),
            Some(("src/tile.rs", 32))
        );
        assert_eq!(link_at(text, 0), None);
    }

    #[test]
    fn code_links_keep_filename_punctuation_but_strip_wrappers() {
        let text = "src/foo(bar).rs:7 foo(src/bar.rs:7) call([src/foo[bar]{baz}=v.rs:8:2]) (test).rs:9 call(Makefile:1)";
        assert_eq!(
            links(text, true).map(|target| file_line(target).unwrap()).collect::<Vec<_>>(),
            [
                ("src/foo(bar).rs", 7),
                ("src/bar.rs", 7),
                ("src/foo[bar]{baz}=v.rs", 8),
                ("(test).rs", 9),
                ("Makefile", 1),
            ]
        );
    }

    #[test]
    fn code_link_quotes_enclose_targets_without_splitting_filenames() {
        let text = r#"src/O'Neil.rs:7 call('src/O'Neil.rs:7') "src/O"Neil.rs:8" `src/O`Neil.rs:9` path='src/bar.rs:7'
            call('label', 'src/a.rs:1') call('src/b.rs:2','src/c.rs:3') src/foo("bar").rs:7 'src/O''Neil.rs:7'"#;
        assert_eq!(links(text, true).collect::<Vec<_>>(), [
            "src/O'Neil.rs:7", "src/O'Neil.rs:7", "src/O\"Neil.rs:8", "src/O`Neil.rs:9", "src/bar.rs:7",
            "src/a.rs:1", "src/b.rs:2", "src/c.rs:3", "src/foo(\"bar\").rs:7", "src/O''Neil.rs:7",
        ]);
    }

    #[test]
    fn quoted_code_links_stop_before_an_external_number_and_keep_inner_quotes() {
        let text = r#""src/lib.rs:7":42 call("src/lib.rs:7":42) path="src/lib.rs:7":42 src/O'Neil.rs:7
            src/schema['old','new'].rs:7 call(src/schema['old.rs:1','new'].rs:7)
            src/schema['old.rs:1']:42 call(src/schema['old.rs:1']:42) src/schema='old.rs:1':42"#;
        assert_eq!(
            links(text, true).map(|label| (label, file_line(label).unwrap())).collect::<Vec<_>>(),
            [
                ("src/lib.rs:7", ("src/lib.rs", 7)),
                ("src/lib.rs:7", ("src/lib.rs", 7)),
                ("src/lib.rs:7", ("src/lib.rs", 7)),
                ("src/O'Neil.rs:7", ("src/O'Neil.rs", 7)),
                ("src/schema['old','new'].rs:7", ("src/schema['old','new'].rs", 7)),
                ("src/schema['old.rs:1','new'].rs:7", ("src/schema['old.rs:1','new'].rs", 7)),
                ("src/schema['old.rs:1']:42", ("src/schema['old.rs:1']", 42)),
                ("src/schema['old.rs:1']:42", ("src/schema['old.rs:1']", 42)),
                ("src/schema='old.rs:1':42", ("src/schema='old.rs:1'", 42)),
            ]
        );
    }

    #[test]
    fn code_link_quote_ownership_distinguishes_paths_from_wrappers_and_lists() {
        for &(text, expected) in CODE_LINK_CASES {
            assert_eq!(
                links(text, true).map(|label| {
                    let (path, line) = file_line(label).unwrap();
                    (label, path, line)
                }).collect::<Vec<_>>(),
                expected,
                "{text}"
            );
        }
    }

    #[test]
    fn hit_tests_a_24000_cell_token_in_under_four_ms() {
        const LINK: &str = "https://example.org/Foo_(bar)";
        let text = format!("{LINK}{}", ")".repeat(24_000 - LINK.len()));
        let fastest = (0..5)
            .map(|_| {
                let start = std::time::Instant::now();
                let hit = link_at(std::hint::black_box(&text), 8);
                let elapsed = start.elapsed();
                assert_eq!(hit, Some(LINK));
                elapsed
            })
            .min()
            .unwrap();
        assert!(fastest < std::time::Duration::from_millis(4), "{fastest:?}");
    }

    #[test]
    fn note_paths_follow_the_note_worktree_or_ref() {
        let note = |props| -> BoardObject {
            serde_json::from_str(&serde_json::json!({
                "id": "obj_note", "type": "note", "rev": 1, "z": 0,
                "frame": {"x": 0, "y": 0, "w": 300, "h": 200},
                "props": props,
            }).to_string()).unwrap()
        };
        let rooted = note(serde_json::json!({"markdown": "src/lib.rs:3", "root": "../review"}));
        let (path, reference) = note_destination(Some(&rooted), "src/lib.rs", "/repo/board");
        assert_eq!(normalized(&path), normalized("/repo/review/src/lib.rs"));
        assert!(reference.is_none());

        let pinned = note(serde_json::json!({
            "markdown": "src/lib.rs:3", "root": "../review", "ref": "feature", "refSha": "abc123",
        }));
        let (path, reference) = note_destination(Some(&pinned), "src/lib.rs", "/repo/board");
        assert_eq!(path, "src/lib.rs");
        assert_eq!(reference, Some(&CodeRef { name: "feature".into(), sha: Some("abc123".into()) }));
    }

    #[test]
    fn board_and_terminal_relative_paths_match_without_opening_a_local_file() {
        assert_eq!(
            normalized(&resolved(".././main.rs", "/repo/src/test")),
            normalized("/repo/src/main.rs")
        );
        assert_eq!(resolved("D:\\repo\\lib.rs", "/other"), "D:\\repo\\lib.rs");
    }
}
