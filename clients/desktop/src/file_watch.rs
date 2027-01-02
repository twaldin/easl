//! Shows what an image or a code tile's file, or the files of a call graph or a note hold when they are saved again,
//! and that they are gone, and loads a page of this machine again that is set so when what it is made of changes. The
//! host does not say so: while such a tile is in view in a window that shows, the viewer looks at the files' times and
//! sizes, all of them at once.

use super::{Availability, Viewer, bodied, browser_verbs::is_served_here, content_links::resolved, graph_body};
use crate::terminal::url_path;
use easl_desktop::{CodeHost, Kind, Link, WebPage, media_file};
use gpui::{Context, Task, Window};
use std::{collections::{BTreeSet, HashMap, VecDeque, hash_map::Entry}, fs, path::{Path, PathBuf}, time::{Duration, Instant}};

const EVERY: Duration = Duration::from_secs(2);
/// Over SSH a look is a process on both ends.
const EVERY_REMOTE: Duration = Duration::from_secs(4);
/// One line per file: its time and size, or nothing for one that is not there. GNU, then BSD.
const SCRIPT: &str = r#"for file; do
  stat -L -c '%y %s' -- "$file" 2>/dev/null || stat -L -f '%Fm %z' -- "$file" 2>/dev/null || echo
done"#;
const LINE: usize = 128;

#[derive(Default)]
pub(super) struct FileWatch {
    /// What each file of a tile was at the last look. It outlives a tile's time in view, so that a
    /// file saved meanwhile shows at once.
    seen: HashMap<(String, String), String>,
    running: Option<Task<()>>,
}

impl FileWatch {
    /// `tile` shows what its files were at these stamps, so it is not the next look that says what they were.
    pub(super) fn read(&mut self, tile: &str, files: Vec<(String, String)>) {
        self.seen.extend(files.into_iter().map(|(path, stamp)| ((tile.to_owned(), path), stamp)));
    }

    /// The tiles whose file is not what it was, with their new stamps.
    /// `first` is told of a tile whose file is looked at for the first time, and says whether it reads that again.
    fn changed(
        &mut self, files: Vec<(String, String)>, stamps: Vec<String>, mut reread: impl FnMut(&str, &str) -> bool,
        mut first: impl FnMut(&str, &str) -> bool,
    ) -> bool {
        let mut changed = false;
        for (file, stamp) in files.into_iter().zip(stamps) {
            match self.seen.entry(file) {
                // A tile that is reading its file now is looked at again.
                Entry::Occupied(mut seen) => if *seen.get() != stamp && reread(&seen.key().0, &seen.key().1) {
                    seen.insert(stamp);
                    changed = true;
                },
                Entry::Vacant(seen) => {
                    changed |= first(&seen.key().0, &seen.key().1);
                    seen.insert(stamp);
                }
            }
        }
        changed
    }
}

/// What each of `paths` is now, and how long it took to look.
pub(super) async fn stamps(host: &CodeHost, paths: Vec<String>) -> Option<(Vec<String>, Duration)> {
    if host.here() {
        return Some(smol::unblock(move || {
            let began = Instant::now();
            let look = |path: &String| {
                let file = fs::metadata(path).ok()?;
                Some(if file.is_dir() { folder(path.into()) } else { format!("{:?} {}", file.modified().ok()?, file.len()) })
            };
            (paths.iter().map(|path| look(path).unwrap_or_default()).collect(), began.elapsed())
        }).await);
    }
    let args: Vec<&str> = paths.iter().map(String::as_str).collect();
    let reply = host.run("look at files", SCRIPT, &args, &[], LINE * args.len(), Duration::from_secs(10)).await.ok()?;
    let lines: Vec<_> = std::str::from_utf8(&reply).ok()?.lines().map(str::to_owned).collect();
    (lines.len() == paths.len()).then_some((lines, Duration::ZERO))
}

/// The newest time of the files in `dir`, how many there are and how large, but for hidden ones and dependencies: those
/// change all the time, and the page does not.
/// shortcut: reads the time of each file at every look, so a large folder is looked at less often, and of the `MOST`
/// nearest only; use the system's file events once that is too late or too few for someone.
fn folder(dir: PathBuf) -> String {
    const MOST: u64 = 200_000;
    let (mut newest, mut count, mut size) = (None, 0, 0);
    let mut dirs = VecDeque::from([dir]);
    while let Some(dir) = dirs.pop_front().filter(|_| count < MOST) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            if name.as_encoded_bytes().starts_with(b".") || name == "node_modules" {
                continue;
            }
            match entry.metadata() {
                Ok(kind) if kind.is_dir() => dirs.push_back(entry.path()),
                Ok(file) => {
                    newest = newest.max(file.modified().ok());
                    count += 1;
                    size += file.len();
                }
                Err(_) => {}
            }
        }
    }
    format!("{newest:?} {count} {size}")
}

/// The folder whose files are behind `page` of this machine: a file's own, else the board's, which the server serves.
fn behind(page: &WebPage, root: &str) -> Option<String> {
    let file = url_path(page.url.split(['?', '#']).next()?.as_bytes());
    match file {
        Some(file) => Some(Path::new(&*file).parent()?.to_str()?.to_owned()),
        None => is_served_here(&page.url).then(|| root.to_owned()),
    }
}

impl Viewer {
    /// An image, a code tile, a call graph or a note that quotes a file is in view.
    pub(super) fn watch_files(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.file_watch.running.is_some() || !window.is_visible() {
            return;
        }
        self.file_watch.running = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok(Some((serial, (link, files)))) = this.update_in(cx, |viewer, window, _| {
                    let files = viewer.watched_files(window);
                    if files.is_none() {
                        viewer.file_watch.running = None;
                    }
                    files.map(|files| (viewer.link, files))
                }) else { return };
                let Some(host) = CodeHost::of(&link) else { return };
                let paths = files.iter().map(|(_, path)| path.clone()).collect();
                let mut pause = if host.here() { EVERY } else { EVERY_REMOTE };
                if let Some((stamps, took)) = stamps(&host, paths).await {
                    pause = pause.max(took * 10);
                    let _ = this.update(cx, |viewer, cx| {
                        if viewer.link != serial {
                            return;
                        }
                        let (images, code, graphs) = (&mut viewer.images, &mut viewer.code, &mut viewer.graphs.calls);
                        let (scene, browsers) = (&viewer.scene, &mut viewer.browsers);
                        let notes = std::cell::RefCell::new(&mut viewer.notes);
                        let reread_attachments = |notes: &mut super::note_tiles::NoteTiles, path: &str| {
                            scene.as_ref().and_then(|scene| notes.reread_attachments_at(&scene.root, path))
                        };
                        let reread = |id: &str, path: &str| {
                            graphs.again(id);
                            let mut notes = notes.borrow_mut();
                            notes.reread_quotes(id);
                            let attachments = reread_attachments(&mut notes, path);
                            let page = scene.as_ref().and_then(|scene| scene.object(id)).filter(|object| object.page.is_some());
                            images.reread(id) && code.reread(id) && page.is_none_or(|page| browsers.load_again(page))
                                && attachments != Some(false)
                        };
                        // It can have changed since the note was read, as an agent goes on once it wrote that.
                        let first = |id: &str, path: &str| {
                            let mut notes = notes.borrow_mut();
                            notes.reread_quotes(id) | (reread_attachments(&mut notes, path) == Some(true))
                        };
                        if viewer.file_watch.changed(files, stamps, reread, first) {
                            cx.notify();
                        }
                    });
                }
                cx.background_executor().timer(pause).await;
            }
        }));
    }

    /// The tiles in view that show files, with their files on the board's host. None ends the watch, which
    /// the next frame that shows one starts again.
    fn watched_files(&mut self, window: &Window) -> Option<(Link, Vec<(String, String)>)> {
        if !window.is_visible() || !matches!(self.availability, Availability::Live) {
            return None;
        }
        let link = self.images.link.clone()?;
        let scene = self.scene.as_ref().filter(|scene| !scene.closed)?;
        let viewport = self.viewport(window);
        let here = self.connection.local();
        let files: Vec<_> = scene.objects.iter()
            .filter(|object| object.kind == Kind::Image || object.live_code_source || object.calls().is_some()
                || object.kind == Kind::Note || here && object.page.as_deref().is_some_and(|page| page.reloads))
            .filter(|object| object.drawable_frame().is_some_and(|frame| {
                let frame = self.camera.screen_frame(frame);
                bodied(frame, self.camera.zoom()) && graph_body(frame, self.camera.zoom()).intersects(viewport)
            }))
            .flat_map(|object| {
                let paths: Vec<_> = match object.kind {
                    Kind::Diagram => object.calls().map_or_else(Vec::new, |calls| super::call_graphs::files(calls, &scene.root).collect()),
                    Kind::Note => self.notes.files(&object.id).map(str::to_owned).collect::<BTreeSet<_>>().into_iter().collect(),
                    Kind::Code => vec![resolved(object.title(), &scene.root).into_owned()],
                    Kind::Browser => object.page.as_deref().and_then(|page| behind(page, &scene.root)).into_iter().collect(),
                    _ => object.media_path.as_deref().and_then(media_file)
                        .map(|path| resolved(&path, &scene.root).into_owned()).into_iter().collect(),
                };
                paths.into_iter().map(|path| (object.id.clone(), path))
            })
            .collect();
        (!files.is_empty()).then_some((link, files))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tile_reads_its_file_again_only_when_the_file_changed_and_no_read_is_on_its_way() {
        let mut watch = FileWatch::default();
        let files = || vec![("a".to_owned(), "/x.png".to_owned()), ("b".to_owned(), "/y.png".to_owned())];
        let look = |watch: &mut FileWatch, stamps: [&str; 2], free: bool| {
            let mut read = Vec::new();
            watch.changed(files(), stamps.map(str::to_owned).into(), |id, _| {
                read.push(id.to_owned());
                free
            }, |_, _| false);
            read
        };
        assert!(look(&mut watch, ["1", ""], true).is_empty());
        assert!(look(&mut watch, ["1", ""], true).is_empty());
        // Saved while the tile was reading: the next look tries again.
        assert_eq!(look(&mut watch, ["2", ""], false), ["a"]);
        assert_eq!(look(&mut watch, ["2", "1"], true), ["a", "b"]);
        assert!(look(&mut watch, ["2", "1"], true).is_empty());
        // Saved between a graph's read of it and the first look.
        watch.read("a", vec![("/new.rs".into(), "1".into())]);
        assert!(watch.changed(vec![("a".into(), "/new.rs".into())], vec!["2".into()], |_, _| true, |_, _| false));
    }

    #[cfg(unix)]
    #[test]
    fn a_host_reports_one_line_for_each_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a \"b\".png");
        std::fs::write(&file, "12345").unwrap();
        let out = std::process::Command::new("sh").args(["-c", SCRIPT, "sh"])
            .args([&dir.path().join("none.png"), &file]).output().unwrap();
        let out = String::from_utf8(out.stdout).unwrap();
        let lines: Vec<_> = out.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "");
        assert!(lines[1].ends_with(" 5"), "{out}");
    }

    #[test]
    fn a_folder_is_another_once_a_file_in_it_is_but_for_what_no_page_is_made_of() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            let file = dir.path().join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        };
        write("css/a.css", "a");
        let look = || folder(dir.path().into());
        let first = look();
        for name in [".git/index", "node_modules/x/a.js", "css/.a.css.swp"] {
            write(name, "x");
        }
        assert_eq!(look(), first);
        write("css/a.css", "ab");
        let second = look();
        assert_ne!(second, first);
        write("b.html", "");
        assert_ne!(look(), second);
    }

    #[test]
    fn a_page_is_made_of_its_folder_or_of_what_the_board_serves() {
        let page = |url: &str| WebPage { url: url.into(), ..WebPage::default() };
        assert_eq!(behind(&page("file:///a%20b/c.html?x#y"), "/board").as_deref(), Some("/a b"));
        assert_eq!(behind(&page("http://localhost:3000/x"), "/board").as_deref(), Some("/board"));
        assert_eq!(behind(&page("https://example.com/"), "/board"), None);
    }
}
