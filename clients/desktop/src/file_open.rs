//! Files that the user drops on the board or opens by a link or by name, each in a tile of its kind.

use super::{
    Viewer, browser_chrome::NEW_BROWSER, browser_host::Go, placement::{Near, free_slot, taken}, web_engine, xy,
};
use crate::terminal::url_path;
pub(super) use easl_desktop::{Media, media};
use easl_desktop::{BatchEdit, EditAction, Frame, Kind, PasteObject, file_url};
use gpui::{Context, ExternalPaths, Window};
use serde_json::{Map, Value};
use std::{
    borrow::Cow,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Whether text names an image, a video or a page as a path, rather than a pattern or a URL.
pub(super) fn media_link(target: &str) -> bool {
    (media(target).is_some() || page(target)) && !target.contains([':', '*', '?', '|', '=']) && !target.contains(char::is_control)
}

/// Whether the file `path` is one that a browser shows: a web page or a PDF.
pub(super) fn page(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(stem, extension)| {
        !stem.is_empty() && !stem.ends_with('/') && ["html", "htm", "pdf"].iter().any(|kind| extension.eq_ignore_ascii_case(kind))
    })
}

fn pdf(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
}

/// The address at which a browser tile shows the page or PDF `path` of a board in `root`, and when it was saved.
fn rendered(path: &Path, root: &str) -> Option<(String, SystemTime)> {
    rendered_from(path, root, std::env::home_dir(), &[std::env::temp_dir(), "/tmp".into(), "/var/tmp".into()])
}

/// A page runs its scripts with the logins of the tiles, the network and its folder. So none for one that is, once its
/// links are followed, neither in the board's `root` nor in a `temporary` folder, or that is a dependency's; and a board
/// that is the `home` folder counts as no root. A name that says PDF shows no page.
fn rendered_from(path: &Path, root: &str, home: Option<PathBuf>, temporary: &[PathBuf]) -> Option<(String, SystemTime)> {
    let real = fs::canonicalize(path).ok()?;
    let home = home.and_then(|home| fs::canonicalize(home).ok());
    let root = fs::canonicalize(root).ok().filter(|root| Some(root) != home.as_ref());
    let inside = temporary.iter().filter_map(|dir| fs::canonicalize(dir).ok()).chain(root).any(|dir| real.starts_with(dir));
    let dependency = [path, &*real].iter().any(|path| path.components().any(|part| part.as_os_str() == "node_modules"));
    let saved = fs::metadata(&real).ok().filter(fs::Metadata::is_file)?.modified().ok()?;
    (inside && !dependency && (!pdf(path) || pdf(&real))).then(|| Some((file_url(real.to_str()?), saved))).flatten()
}

/// What the spellings of one page's address have in common: the scheme and the host in small letters, no port that
/// goes without saying, and `/` for no path. Of a file, the file alone, wherever in it the page went.
fn address(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme == "file" {
        return url_path(url.split(['?', '#']).next()?.as_bytes()).map(Cow::into_owned);
    }
    let (host, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let host = host.to_ascii_lowercase();
    let host = host.strip_suffix(if scheme == "https" { ":443" } else { ":80" }).unwrap_or(&host);
    Some(format!("{scheme}://{host}{}{path}", if path.starts_with('/') { "" } else { "/" }))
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

/// The type and the size of a new tile for the file `path` that shows no page, as Swift has them.
fn shape(path: &str) -> (&'static str, [f64; 2]) {
    match media(path) {
        Some(Media::Image) => ("image", [640., 506.]),
        Some(Media::Video) => ("video", [640., 386.]),
        None => ("code", CODE),
    }
}

/// A new tile for the file `path` under the board's root.
fn tile(path: String, kind: &str, frame: Frame, group: Option<&str>) -> PasteObject {
    made(kind, Map::from_iter([("path".to_owned(), Value::String(path))]), frame, group)
}

fn made(kind: &str, props: Map<String, Value>, frame: Frame, group: Option<&str>) -> PasteObject {
    PasteObject {
        source: String::new(),
        kind: kind.into(),
        frame,
        props,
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

    /// Files dropped from another program belong to the page if it takes them. Images go to a live
    /// terminal; the rest open on the board where they land.
    pub(super) fn drop_files(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        let position = xy(window.mouse_position());
        let paths = paths.paths();
        if paths.is_empty() || self.drag.is_some() || !self.viewport(window).contains(position)
            || self.dialogs().into_iter().any(|open| open)
        {
            self.end_browser_file_drag();
            return;
        }
        let page = self.browser_file_drop(position, paths, window);
        if page.is_none() && self.drop_on_terminal(position, paths, window, cx) {
            return;
        }
        let (at, view, group) = (self.camera.world(position), self.board_view(window), self.entered_group.clone());
        let paths = paths.to_vec();
        if let Some(page) = page {
            let scope = (self.link, self.edit_scene().map(|scene| scene.epoch));
            cx.spawn(async move |this, cx| {
                if page.recv().await == Ok(true) {
                    return;
                }
                let _ = this.update(cx, |viewer, cx| {
                    if (viewer.link, viewer.edit_scene().map(|scene| scene.epoch)) == scope {
                        viewer.drop_board_files(at, view, group, paths, cx);
                    }
                });
            }).detach();
        } else {
            self.drop_board_files(at, view, group, paths, cx);
        }
    }

    fn drop_board_files(
        &mut self, at: [f64; 2], view: Frame, group: Option<String>, paths: Vec<PathBuf>, cx: &mut Context<Self>,
    ) {
        let Some(scene) = self.edit_scene().filter(|scene| !scene.closed) else {
            return self.say("Board editing is unavailable.", cx);
        };
        if !self.connection.local() {
            return self.say("Can't drop files on a remote board.", cx);
        }
        let scope = (self.link, scene.epoch);
        let (root, mut taken) = (scene.root.clone(), taken(scene, group.as_deref(), Some(at)));
        let into = group.clone();
        let machine = self.browsers.machine();
        let found = cx.background_executor().spawn(async move {
            dropped(&root, &paths).into_iter()
                .map(|path| {
                    let shown = page(&path).then(|| rendered(&Path::new(&root).join(&path), &root)).flatten();
                    if let Some((url, _)) = shown {
                        let frame = free_slot(NEW_BROWSER, Near::Corner(at), &taken, Some(view));
                        taken.push(frame);
                        let mut props = Map::from_iter([("url".to_owned(), Value::String(url))]);
                        props.extend(machine.clone().map(|machine| ("drawingMachine".to_owned(), machine)));
                        return made("browser", props, frame, group.as_deref());
                    }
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

    /// Shows the image, video or page `path`: in the tile that has it, else in a new one, beside the tile `beside` if
    /// it is a link in one, or in view. One that no tile of a local board shows opens in the system's own viewer.
    pub(super) fn open_media(&mut self, path: &str, beside: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.edit_scene().filter(|scene| !scene.closed) else { return };
        let local = self.connection.local();
        if page(path) {
            let path = super::content_links::resolved(path, &scene.root).into_owned();
            // The browser here has none of the files of another machine: a page opens as its text, which a PDF has none of.
            return match local {
                true => self.open_page_file(path, beside, window, cx),
                false if pdf(Path::new(&path)) => self.say("A PDF opens only on the board's own machine.", cx),
                false => self.open_code_at(&path, 1, None, window, cx),
            };
        }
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
        let frame = self.tile_frame(size, beside, window);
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

    fn tile_frame(&self, size: [f64; 2], beside: Option<&str>, window: &Window) -> Frame {
        match beside.and_then(|id| self.scene.as_ref()?.object(id)) {
            Some(tile) => self.frame_beside(tile.frame, size, window),
            None => self.new_tile_frame(size, window),
        }
    }

    /// Shows the page or PDF `path` of this machine as a browser does, where that is safe. The text of a page elsewhere
    /// opens as code, and a PDF, which has none, in the system's own viewer.
    fn open_page_file(&mut self, path: String, beside: Option<&str>, window: &Window, cx: &mut Context<Self>) {
        let Some(scene) = self.edit_scene() else { return };
        let (scope, root, beside) = ((self.link, scene.epoch), scene.root.clone(), beside.map(str::to_owned));
        let found = cx.background_executor().spawn(async move {
            let found = rendered(Path::new(&path), &root).ok_or_else(|| Path::new(&path).is_file());
            (path, found)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (path, found) = found.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                if viewer.edit_scene().is_none_or(|scene| (viewer.link, scene.epoch) != scope) {
                    return;
                }
                match found {
                    Ok((url, saved)) => viewer.open_web_page(&url, Some(saved), beside.as_deref(), window, cx),
                    Err(false) => viewer.say("File not found.", cx),
                    Err(true) if pdf(Path::new(&path)) => cx.open_with_system(Path::new(&path)),
                    Err(true) => viewer.open_code_at(&path, 1, None, window, cx),
                }
            });
        }).detach();
    }

    /// Shows the page at `url`: in the nearest tile that has it, which loads it again if it is of a file that was
    /// `saved` since, else in a new one, beside the tile `beside` if it is a link in one.
    /// Where no browser can draw it in a tile, the system shows it.
    pub(super) fn open_web_page(
        &mut self, url: &str, saved: Option<SystemTime>, beside: Option<&str>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        if web_engine::find_browser().is_err() {
            return cx.open_url(url);
        }
        let Some(scene) = self.edit_scene().filter(|scene| !scene.closed) else {
            return self.say("Board editing is unavailable.", cx);
        };
        let from = beside.or(self.selection.single()).and_then(|id| scene.object(id)).map(|tile| super::center(tile.frame));
        let far = |frame: Frame| from.map_or(0., |[x, y]| {
            let [at, down] = super::center(frame);
            (at - x).hypot(down - y)
        });
        let wanted = address(url);
        let shown = scene.on_board().filter(|object| {
            // Another machine's app has another file at that address.
            object.page.as_deref().is_some_and(|page| page.profile.is_none() && address(&page.url) == wanted)
                && (saved.is_none() || self.browsers.draws(object))
        }).filter_map(|object| Some((object, object.drawable_frame()?))).min_by(|a, b| far(a.1).total_cmp(&far(b.1)));
        if let Some((tile, _)) = shown {
            let stale = saved.is_some_and(|saved| self.browsers.loaded_before(tile, saved));
            let id = tile.id.clone();
            if stale && let Some(tile) = self.scene.as_ref().and_then(|scene| scene.object(&id)) {
                self.browsers.go(tile, Go::Reload);
            }
            self.leave_tile(window, cx);
            self.show_new(&id, window);
            self.acknowledge_selection(false, cx);
            self.attention.focus_tile = Some(id);
            return cx.notify();
        }
        if self.edits.busy() {
            return self.say("Another edit is still saving.", cx);
        }
        let epoch = scene.epoch;
        let action = EditAction::CreateBrowser {
            frame: self.tile_frame(NEW_BROWSER, beside, window), url: url.into(), drawer: self.browsers.machine(),
        };
        self.leave_tile(window, cx);
        let edit = self.edits.author(epoch, action);
        self.send_edit(edit);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_links_are_paths_of_images_videos_and_pages_only() {
        for path in ["shot.png", "out/Chart.SVG", "/tmp/a b.jpeg", "clips/run.mov"] {
            assert!(media_link(path), "{path}");
        }
        for path in [".png", "dir/.gif", "src/main.rs", "*.png", "https://e.com/a.html", "a.html:3", ".pdf", "x=a.png"] {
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

    #[cfg(unix)]
    #[test]
    fn a_page_shows_as_a_browser_does_only_where_that_is_safe() {
        let dir = tempfile::tempdir().unwrap();
        let [root, home] = ["home/board", "home"].map(|name| dir.path().join(name));
        for name in ["home/board/a b.html", "home/board/Report.PDF", "home/board/node_modules/x/index.html", "home/page.html", "tmp/a.html"] {
            fs::create_dir_all(dir.path().join(name).parent().unwrap()).unwrap();
            fs::write(dir.path().join(name), "x").unwrap();
        }
        #[cfg(unix)]
        for (link, target) in [("out.html", "../page.html"), ("page.pdf", "a b.html")] {
            std::os::unix::fs::symlink(target, root.join(link)).unwrap();
        }
        let shown = |path: &str, root: &Path| {
            rendered_from(&dir.path().join("home").join(path), root.to_str().unwrap(), Some(home.clone()), &[dir.path().join("tmp")])
        };
        let (url, _) = shown("board/a b.html", &root).unwrap();
        assert!(url.starts_with("file:///") && url.ends_with("/home/board/a%20b.html"), "{url}");
        assert!(shown("board/Report.PDF", &root).is_some());
        for path in ["board/node_modules/x/index.html", "page.html", "board/out.html", "board/page.pdf", "board/gone.html", "board"] {
            assert_eq!(shown(path, &root), None, "{path}");
        }
        assert_eq!(shown("board/a b.html", &home), None, "a board that is the home folder");
        assert!(shown("../tmp/a.html", &home).is_some());
    }

    #[test]
    fn the_spellings_of_an_address_are_one_page() {
        let same = |a: &str, b: &str| address(a) == address(b);
        assert!(same("HTTPS://Example.com", "https://example.com:443/"));
        assert!(same("http://localhost:80?q", "http://LOCALHOST/?q"));
        assert!(same("file:///a%20b.html#top", "file:///a b.html"));
        for (a, b) in [("http://a.b/", "https://a.b/"), ("http://a.b/x", "http://a.b/X"), ("http://a.b/#x", "http://a.b/"),
            ("http://a.b:81/", "http://a.b/"), ("file:///a.html", "file:///b.html")] {
            assert!(!same(a, b), "{a} {b}");
        }
    }
}
