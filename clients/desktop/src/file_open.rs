//! Files that the user drops on the board or opens by a link or by name, each in a tile of its kind.

use super::{Viewer, center, xy};
use easl_desktop::{BatchEdit, EditAction, Frame, Kind, PasteObject, Scene};
use gpui::{Context, ExternalPaths, Window};
use serde_json::{Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

const GAP: f64 = 24.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Media {
    Image,
    Video,
}

/// What the file `path` names shows as, by its extension. None for text, a page or a PDF.
pub(super) fn media(path: &str) -> Option<Media> {
    let (stem, extension) = path.rsplit_once('.')?;
    let is = |kinds: &[&str]| kinds.iter().any(|kind| extension.eq_ignore_ascii_case(kind));
    if stem.is_empty() || stem.ends_with('/') {
        None
    } else if is(&["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "tif", "tiff", "heic", "heif"]) {
        Some(Media::Image)
    } else if is(&["mp4", "m4v", "mov"]) {
        Some(Media::Video)
    } else {
        None
    }
}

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

/// The spot nearest `frame` that is clear of the tiles in `taken`, beside one of them unless
/// `frame` is clear itself.
pub(super) fn clear_spot(frame: Frame, taken: &[Frame]) -> Frame {
    let clear = |at: Frame| {
        let room = Frame { x: at.x - GAP + 1., y: at.y - GAP + 1., w: at.w + 2. * GAP - 2., h: at.h + 2. * GAP - 2. };
        !taken.iter().any(|tile| tile.intersects(room))
    };
    if clear(frame) {
        return frame;
    }
    let far = |at: &Frame| (at.x - frame.x).hypot(at.y - frame.y);
    taken.iter()
        .flat_map(|tile| [
            Frame { x: tile.x + tile.w + GAP, ..frame },
            Frame { x: tile.x - frame.w - GAP, ..frame },
            Frame { y: tile.y + tile.h + GAP, ..frame },
            Frame { y: tile.y - frame.h - GAP, ..frame },
            Frame { x: tile.x + tile.w + GAP, y: tile.y, ..frame },
            Frame { x: tile.x, y: tile.y + tile.h + GAP, ..frame },
        ])
        .filter(|at| clear(*at))
        .min_by(|a, b| far(a).total_cmp(&far(b)))
        .unwrap_or(frame)
}

/// A new tile for the file `path` under the board's root, near `at`: Swift's default size.
fn tile(path: String, at: [f64; 2], taken: &mut Vec<Frame>, group: Option<&str>) -> PasteObject {
    let (kind, w, h) = match media(&path) {
        Some(Media::Image) => ("image", 640., 506.),
        Some(Media::Video) => ("video", 640., 386.),
        None => ("code", 640., 446.),
    };
    let frame = clear_spot(Frame { x: at[0], y: at[1], w, h }, taken);
    taken.push(frame);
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

pub(super) fn taken(scene: &Scene) -> Vec<Frame> {
    scene.objects.iter()
        .filter(|object| object.kind != Kind::Group && !super::drawing(&object.kind))
        .filter_map(|object| object.drawable_frame())
        .collect()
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
        if paths.is_empty() || self.drag.is_some() || self.drawer || !self.viewport(window).contains(position)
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
        let (root, mut taken) = (scene.root.clone(), taken(scene));
        let (at, group) = (self.camera.world(position), self.entered_group.clone());
        let into = group.clone();
        let paths = paths.to_vec();
        let found = cx.background_executor().spawn(async move {
            dropped(&root, &paths).into_iter()
                .map(|path| tile(path, at, &mut taken, group.as_deref()))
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
        let mut taken = taken(scene);
        let on_disk = local.then(|| Path::new(&scene.root).join(&file));
        let [x, y] = self.camera.world(center(self.navigation_viewport(window)));
        let group = self.entered_group.clone();
        let into = group.clone();
        self.leave_tile(window, cx);
        let found = cx.background_executor().spawn(async move {
            let missing = on_disk.is_some_and(|file| !file.is_file());
            (!missing).then(|| tile(file, [x - 320., y - 220.], &mut taken, group.as_deref()))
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

    #[test]
    fn several_new_tiles_land_clear_of_the_board_and_each_other() {
        let mut taken = vec![Frame { x: 0., y: 0., w: 300., h: 200. }, Frame { x: 400., y: 0., w: 300., h: 200. }];
        for n in 0..6 {
            tile(format!("{n}.png"), [120., 60.], &mut taken, None);
        }
        for (n, a) in taken.iter().enumerate() {
            assert!(taken[n + 1..].iter().all(|b| !a.intersects(*b)), "{taken:?}");
        }
        let free = Frame { x: 5000., y: 5000., w: 640., h: 506. };
        assert_eq!(clear_spot(free, &taken), free);
    }
}
