//! Copy as Image, Save as PNG and Save Note as Markdown.

use super::{Viewer, drawing, radius, view_render::Plan};
use crate::offscreen;
use easl_desktop::{BoardObject, Kind, Scene};
use gpui::{Context, SharedString, Window};
use image::RgbaImage;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::Duration,
};

/// Pixels to a point of the board, if no side then has more than the other.
const SCALE: f64 = 2.;
const LONGEST: f64 = 8_000.;
/// How long the tiles may take to show what they have.
const TIMEOUT: Duration = Duration::from_secs(8);

/// What a picture of `selected` shows: a group with its members.
fn pictured(scene: &Scene, selected: impl Iterator<Item = String>) -> HashSet<String> {
    let mut left: Vec<_> = selected.collect();
    let mut shown = HashSet::new();
    while let Some(id) = left.pop() {
        if let Some(object) = scene.object(&id) {
            left.extend(object.members().iter().filter(|id| !shown.contains(*id)).cloned());
            shown.insert(id);
        }
    }
    shown
}

/// A file name from a tile's title: its last part, without the characters that a file system
/// refuses, and with `extension` once.
fn file_name(object: Option<&BoardObject>, extension: &str) -> String {
    let title = object.map_or("easl", |object| object.title());
    let title = match object.map(|object| &object.kind) {
        Some(Kind::Note | Kind::Group | Kind::Terminal) => title.lines().next().unwrap_or_default(),
        _ => title.trim_end_matches('/').rsplit('/').next().unwrap_or_default(),
    };
    let mut name: String = title.chars().take(80)
        .map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { '-' } else { c }).collect();
    if let Some(stem) = Path::new(&name).file_stem().and_then(|stem| stem.to_str())
        && let Some(known) = Path::new(&name).extension().and_then(|known| known.to_str())
        && ["png", "jpg", "jpeg", "gif", "webp", "svg", "html", "md", "pdf"].contains(&known.to_ascii_lowercase().as_str())
    {
        name = stem.to_owned();
    }
    let name = name.trim_matches(|c: char| c == '.' || c == '-' || c.is_whitespace());
    format!("{}.{extension}", if name.is_empty() { "easl" } else { name })
}

/// Makes the corners outside a tile's round ones clear, as the board shows there.
fn round_corners(picture: &mut RgbaImage, radius: f32) {
    let (width, height) = picture.dimensions();
    let reach = (radius.ceil() as u32).min(width / 2).min(height / 2);
    for y in 0..reach {
        for x in 0..reach {
            let [dx, dy] = [x, y].map(|at| radius - at as f32 - 0.5);
            let alpha = ((radius - dx.max(0.).hypot(dy.max(0.)) + 0.5).clamp(0., 1.) * 255.).round() as u8;
            for (x, y) in [(x, y), (width - 1 - x, y), (x, height - 1 - y), (width - 1 - x, height - 1 - y)] {
                picture.get_pixel_mut(x, y).0[3] = alpha;
            }
        }
    }
}

/// Where Save starts: the folder of the last save, or the user's downloads.
fn folder(last: Option<PathBuf>) -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    last.into_iter().chain([home.join("Downloads")]).find(|dir| dir.is_dir()).unwrap_or(home)
}

/// Writes `bytes` in `dir` under `name`, or `name 2` and so on where that exists.
fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write as _;

    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    for count in 1.. {
        let path = dir.join(if count == 1 { name.to_owned() } else { format!("{stem} {count}.{extension}") });
        match std::fs::File::create_new(&path) {
            Ok(mut file) => return file.write_all(bytes).map(|()| path),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    unreachable!()
}

/// Writes `bytes` to the path that the file dialog gave. It asked before it gave a file that
/// exists, but not about the one that `name`'s extension makes of the path.
fn write_chosen(path: PathBuf, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    if path.extension().is_none() && let Some((_, extension)) = name.rsplit_once('.')
        && let (Some(dir), Some(stem)) = (path.parent(), path.file_name().and_then(|stem| stem.to_str()))
    {
        return write_new(dir, &format!("{stem}.{extension}"), bytes);
    }
    std::fs::write(&path, bytes).map(|()| path)
}

impl Viewer {
    fn picture_said(&mut self, notice: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.edits.notice = Some(notice.into());
        cx.notify();
    }

    pub(super) fn picture_selection(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !offscreen::DRAWS {
            return self.picture_said("Pictures are available on Linux only.", cx);
        }
        let Some(scene) = self.scene.as_ref() else { return };
        let selected: Vec<_> = self.selection.objects(scene).filter(|object| object.drawable_frame().is_some()).collect();
        if selected.is_empty() {
            return self.picture_said("Select a tile first.", cx);
        }
        let Some(key) = self.board_tabs.active_key().cloned() else {
            return self.picture_said("The host does not answer.", cx);
        };
        let one = if let [object] = selected[..] { Some(object) } else { None };
        let name = file_name(one, "png");
        let rounded = one.is_some_and(|object| !drawing(&object.kind));
        let selected: Vec<_> = selected.iter().map(|object| object.id.clone()).collect();
        let studio = self.studio(&key, window.scale_factor(), cx);
        let drawn = cx.background_executor().spawn(async move {
            let scene = studio.scene(key.board()).await.map_err(|failure| failure.message)?;
            let one = scene.object(&selected[0]).filter(|_| rounded).map(|object| (object.frame, object.kind == Kind::Group));
            let shown = pictured(&scene, selected.into_iter());
            let plan = Plan::alone(&scene, shown, SCALE, LONGEST).ok_or("The selection is gone.")?;
            let mut shot = studio.shoot(scene, &plan, TIMEOUT).await.map_err(|failure| failure.message)?;
            if let Some((frame, group)) = one {
                round_corners(&mut shot.picture, (radius(frame, group, 1.) * shot.scale) as f32);
            }
            let mut bytes = Vec::new();
            shot.picture.write_with_encoder(image::codecs::png::PngEncoder::new(&mut bytes)).map_err(|err| err.to_string())?;
            Ok::<_, String>(bytes)
        });
        cx.spawn(async move |this, cx| {
            let drawn = drawn.await;
            let _ = this.update(cx, |viewer, cx| match drawn {
                Err(problem) => viewer.picture_said(format!("Could not draw the picture: {problem}"), cx),
                Ok(bytes) if save => viewer.save_file(bytes, name, cx),
                Ok(bytes) => {
                    let copied = crate::clipboard::write_png(cx, bytes);
                    cx.spawn(async move |this, cx| {
                        let notice = if copied.await { "Copied as image." } else { "Could not write to the clipboard." };
                        let _ = this.update(cx, |viewer, cx| viewer.picture_said(notice, cx));
                    }).detach();
                }
            });
        }).detach();
    }

    pub(super) fn save_note_markdown(&mut self, cx: &mut Context<Self>) {
        let Some(scene) = self.scene.as_ref() else { return };
        let Some(note) = self.selection.single().and_then(|id| scene.object(id)).filter(|note| note.kind == Kind::Note) else {
            return self.picture_said("Select a note first.", cx);
        };
        let Some(host) = self.host.clone() else {
            return self.picture_said("The host does not answer.", cx);
        };
        let (epoch, id, name) = (scene.epoch, note.id.clone(), file_name(Some(note), "md"));
        cx.spawn(async move |this, cx| {
            let read = host.note(epoch, id).await;
            let _ = this.update(cx, |viewer, cx| match read {
                Ok(note) => viewer.save_file(note.markdown.into_bytes(), name, cx),
                Err(err) => viewer.picture_said(format!("Could not read the note: {err}"), cx),
            });
        }).detach();
    }

    pub(super) fn save_browser_pdf(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.selected_browser_page() else { return };
        let name = file_name(self.selected_browser(), "pdf");
        cx.spawn(async move |this, cx| {
            let result = live.pdf().await;
            let _ = this.update(cx, |viewer, cx| match result {
                Ok(bytes) => viewer.save_file(bytes, name, cx),
                Err(error) => viewer.picture_said(format!("Could not save the page: {}", error.message), cx),
            });
        }).detach();
    }

    /// Asks where to write `bytes`. Without a file dialog they go to the folder it would show.
    fn save_file(&mut self, bytes: Vec<u8>, name: String, cx: &mut Context<Self>) {
        let last = self.saved_in.clone();
        cx.spawn(async move |this, cx| {
            let dir = smol::unblock(move || folder(last)).await;
            let asked = cx.update(|cx| cx.prompt_for_new_path(&dir, Some(&name)));
            let path = match asked.await {
                Ok(Ok(Some(path))) => Some(path),
                Ok(Err(_)) => None,
                Ok(Ok(None)) | Err(_) => return,
            };
            let written = smol::unblock(move || match path {
                Some(path) => write_chosen(path, &name, &bytes),
                None => write_new(&dir, &name, &bytes),
            }).await;
            let _ = this.update(cx, |viewer, cx| match written {
                Ok(path) => {
                    let notice = format!("Saved {}", path.display());
                    viewer.saved_in = path.parent().map(Path::to_owned);
                    viewer.picture_said(notice, cx);
                }
                Err(err) => viewer.picture_said(format!("Could not save: {err}"), cx),
            });
        }).detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(kind: &str, title: &str) -> BoardObject {
        serde_json::from_str(&serde_json::json!({
            "id": "obj_1", "type": kind, "z": 1, "rev": 1,
            "frame": {"x": 0, "y": 0, "w": 300, "h": 200}, "props": {"title": title, "path": title},
        }).to_string()).unwrap()
    }

    #[test]
    fn a_saved_picture_is_named_for_its_tile_and_never_leaves_the_folder() {
        for (kind, title, name) in [
            ("code", "src/viewer/main.rs", "main.rs.png"),
            ("image", "shots/Before.PNG", "Before.png"),
            ("note", "Plan: A/B\ntomorrow", "Plan- A-B.png"),
            ("note", "../..", "easl.png"),
        ] {
            assert_eq!(file_name(Some(&tile(kind, title)), "png"), name);
        }
        assert_eq!(file_name(Some(&tile("note", "notes.md")), "md"), "notes.md");
        assert_eq!(file_name(None, "png"), "easl.png");
    }

    #[test]
    fn a_save_replaces_only_the_file_that_the_dialog_asked_about() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::write(at("report.png"), "old").unwrap();
        assert_eq!(write_chosen(at("report"), "Tile.png", b"new").unwrap(), at("report 2.png"));
        assert_eq!(std::fs::read(at("report.png")).unwrap(), b"old");
        assert_eq!(write_chosen(at("report.png"), "Tile.png", b"new").unwrap(), at("report.png"));
        assert_eq!(std::fs::read(at("report.png")).unwrap(), b"new");
    }
}
