use super::{CanvasHit, Tool, Viewer, center, xy};
use easl_desktop::{EditAction, Frame, Kind};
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
pub(super) fn links(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`'))
        .filter_map(|word| {
            let word = word.trim_start_matches(['(', '[', '{', '*', '~']);
            let mut target = word.trim_end_matches(['.', ',', ';', '!', '*', '~']);
            for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
                while target.ends_with(close)
                    && target.bytes().filter(|&b| b == close as u8).count()
                        > target.bytes().filter(|&b| b == open as u8).count()
                {
                    target = &target[..target.len() - 1];
                }
            }
            target = target.trim_end_matches(['.', ',', ';', '!', ':']);
            (web(target) || file_line(target).is_some()).then_some(target)
        })
}

pub(super) fn link_at(text: &str, byte: usize) -> Option<&str> {
    links(text).find(|target| {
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
        if web(target) {
            cx.open_url(target);
        } else if let Some((path, line)) = file_line(target) {
            self.open_code_at(path, line, root, window, cx);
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
        let Some(scene) = self.edit_scene() else {
            return;
        };
        let root = root.filter(|root| !root.is_empty()).unwrap_or(&scene.root);
        let destination = resolved(path, root);
        let wanted = normalized(&destination);
        let existing = scene.on_board().find_map(|object| {
            if object.kind != Kind::Code || !object.live_code_source || object.archived() {
                return None;
            }
            let file = resolved(
                object.title(),
                object.file_root.as_deref().unwrap_or(&scene.root),
            );
            if normalized(&file) != wanted {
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
                .author(epoch, EditAction::CreateCode { frame, path, line });
            self.send_edit(edit);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_exclude_wrappers_and_keep_url_parentheses_and_column() {
        let text = "(src/tile.rs:32:9) [https://example.org/Foo_(bar)]. `bad.rs:0`";
        assert_eq!(
            links(text).collect::<Vec<_>>(),
            ["src/tile.rs:32:9", "https://example.org/Foo_(bar)"]
        );
        assert_eq!(
            file_line(link_at(text, 6).unwrap()),
            Some(("src/tile.rs", 32))
        );
        assert_eq!(link_at(text, 0), None);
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
