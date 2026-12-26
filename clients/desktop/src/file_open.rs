//! Files that the user drops on the board or opens by a link or by name, each in a tile of its kind.

use super::{Viewer, placement::{Near, free_slot, taken}, xy};
pub(super) use easl_desktop::{Media, media};
use easl_desktop::{BatchEdit, EditAction, Frame, Kind, PasteObject};
use gpui::{Context, ExternalPaths, Window};
use serde_json::{Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Whether text names an image or a video as a path, rather than a pattern or a URL.
pub(super) fn media_link(target: &str) -> bool {
    media(target).is_some() && !target.contains([':', '*', '?', '|', '=']) && !target.contains(char::is_control)
}

/// `path` relative to the board's root, as tiles store it. None if it is outside.
fn inside(path: &str, root: &str) -> Option<String> {
    let resolved = super::content_links::resolved(path, root);
    let (_, file) = super::content_links::normalized(&resolved);
    let (_, root) = super::content_links::normalized(root);
    (file.len() > root.len() && file.starts_with(&root)).then(|| file[root.len()..].join("/"))
}

/// The size of a new code tile, as Swift has it.
pub(super) const CODE: [f64; 2] = [640., 446.];

/// The type and the size of a new tile for the file `path`, as Swift has them.
fn shape(path: &str) -> (&'static str, [f64; 2]) {
    match media(path) {
        Some(Media::Image) => ("image", [640., 506.]),
        Some(Media::Video) => ("video", [640., 386.]),
        None => ("code", CODE),
    }
}

/// A new tile for the file `path` under the board's root.
fn tile(path: String, kind: &str, frame: Frame, group: Option<&str>) -> PasteObject {
    PasteObject {
        source: String::new(),
        kind: kind.into(),
        frame,
        props: Map::from_iter([("path".to_owned(), Value::String(path))]),
        parent: None,
        group: group.map(str::to_owned),
        selected: true,
    }
}

/// The regular files among `paths` that are inside `root`, by their paths there.
fn dropped(root: &str, paths: &[PathBuf]) -> Vec<String> {
    let Ok(root) = fs::canonicalize(root) else { return Vec::new() };
    paths.iter()
        .filter_map(|path| {
            let path = fs::canonicalize(path).ok()?;
            let inside = path.strip_prefix(&root).ok()?.to_str()?.to_owned();
            path.is_file().then_some(inside)
        })
        .collect()
}

impl Viewer {
    fn say(&mut self, notice: &'static str, cx: &mut Context<Self>) {
        self.edits.notice = Some(notice.into());
        cx.notify();
    }

    /// Creates `tiles` in `group` in one step, unless the board moved on from `scope` while they
    /// were found.
    fn create_files(&mut self, scope: (u64, u64), tiles: Vec<PasteObject>, group: Option<String>, cx: &mut Context<Self>) {
        let Some(scene) = self.edit_scene().filter(|scene| (self.link, scene.epoch) == scope) else { return };
        if self.edits.busy() {
            return self.say("Another edit is still saving.", cx);
        }
        let notice = if tiles.len() == 1 { "Opened file.".into() } else { format!("Opened {} files.", tiles.len()) };
        let action = EditAction::Batch {
            rev: scene.revision,
            edit: BatchEdit::Paste { objects: tiles, notice, group },
        };
        let edit = self.edits.author(scope.1, action);
        self.send_edit(edit);
        cx.notify();
    }

    /// Files dropped from another program: images go to the live terminal under the pointer, and
    /// anything else opens where it lands.
    pub(super) fn drop_files(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        let position = xy(window.mouse_position());
        let paths = paths.paths();
        if paths.is_empty() || self.drag.is_some() || !self.viewport(window).contains(position)
            || self.dialogs().into_iter().any(|open| open)
            || self.drop_on_terminal(position, paths, window, cx)
        {
            return;
        }
        let Some(scene) = self.edit_scene().filter(|scene| !scene.closed) else {
            return self.say("Board editing is unavailable.", cx);
        };
        if !self.connection.local() {
            return self.say("Can't drop files on a remote board.", cx);
        }
        let scope = (self.link, scene.epoch);
        let (at, group) = (self.camera.world(position), self.entered_group.clone());
        let (root, mut taken) = (scene.root.clone(), taken(scene, group.as_deref(), Some(at)));
        let view = self.board_view(window);
        let into = group.clone();
        let paths = paths.to_vec();
        let found = cx.background_executor().spawn(async move {
            dropped(&root, &paths).into_iter()
                .map(|path| {
                    let (kind, size) = shape(&path);
                    let frame = free_slot(size, Near::Corner(at), &taken, Some(view));
                    taken.push(frame);
                    tile(path, kind, frame, group.as_deref())
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let tiles = found.await;
            let _ = this.update(cx, |viewer, cx| {
                if tiles.is_empty() {
                    viewer.say("Not in the board folder.", cx);
                } else {
                    viewer.create_files(scope, tiles, into, cx);
                }
            });
        }).detach();
    }

    /// Shows the image or video `path`: in the tile that has it, else in a new one in view. One
    /// outside a local board's root opens in the system's own viewer.
    pub(super) fn open_media(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.edit_scene().filter(|scene| !scene.closed) else { return };
        let local = self.connection.local();
        let Some(file) = inside(path, &scene.root) else {
            if local {
                cx.open_with_system(Path::new(&*super::content_links::resolved(path, &scene.root)));
            } else {
                self.say("Not in the board folder.", cx);
            }
            return;
        };
        let shown = scene.on_board().find_map(|object| {
            if !matches!(object.kind, Kind::Image | Kind::Video) || object.archived() {
                return None;
            }
            let path = easl_desktop::media_file(object.media_path.as_deref()?)?;
            (inside(&path, &scene.root).as_ref() == Some(&file)).then_some((object.id.clone(), object.drawable_frame()?))
        });
        if let Some((id, frame)) = shown {
            self.release_composer();
            self.show_link_target(&id, frame, window);
            self.acknowledge_selection(false, cx);
            self.keyboard.focus(window, cx);
            return cx.notify();
        }
        let scope = (self.link, scene.epoch);
        let on_disk = local.then(|| Path::new(&scene.root).join(&file));
        let (kind, size) = shape(&file);
        let frame = self.new_tile_frame(size, window);
        let group = self.entered_group.clone();
        let into = group.clone();
        self.leave_tile(window, cx);
        let found = cx.background_executor().spawn(async move {
            let missing = on_disk.is_some_and(|file| !file.is_file());
            (!missing).then(|| tile(file, kind, frame, group.as_deref()))
        });
        cx.spawn(async move |this, cx| {
            let tile = found.await;
            let _ = this.update(cx, |viewer, cx| match tile {
                Some(tile) => viewer.create_files(scope, vec![tile], into, cx),
                None => viewer.say("File not found.", cx),
            });
        }).detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_links_are_image_and_video_paths_only() {
        for path in ["shot.png", "out/Chart.SVG", "/tmp/a b.jpeg", "clips/run.mov"] {
            assert!(media_link(path), "{path}");
        }
        for path in [".png", "dir/.gif", "src/main.rs", "*.png", "https://e.com/a.png", "a.png:3", "report.pdf", "x=a.png"] {
            assert!(!media_link(path), "{path}");
        }
    }

    #[test]
    fn paths_outside_the_root_are_refused_however_they_are_spelled() {
        assert_eq!(inside("shots/../a.png", "/r/app").as_deref(), Some("a.png"));
        assert_eq!(inside("/r/app/shots/a.png", "/r/app/").as_deref(), Some("shots/a.png"));
        for path in ["../a.png", "/r/application/a.png", "/r/app", "/tmp/a.png"] {
            assert_eq!(inside(path, "/r/app"), None, "{path}");
        }
    }

    #[test]
    fn dropped_files_must_be_regular_and_really_inside_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("board");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/in.png"), "x").unwrap();
        fs::write(dir.path().join("out.png"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("out.png"), root.join("link.png")).unwrap();
        let paths = [root.join("sub/in.png"), root.join("sub"), dir.path().join("out.png"), root.join("gone.rs"),
            root.join("link.png")];
        let inside = Path::new("sub").join("in.png").to_str().unwrap().to_owned();
        assert_eq!(dropped(root.to_str().unwrap(), &paths), [inside]);
    }
}
