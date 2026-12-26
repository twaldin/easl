//! Shows what an image or a code tile's file, or a call graph's files hold when they are saved again, and that they
//! are gone. The host does not say so: while such a tile is in view in a window that shows, the viewer looks at the
//! files' times and sizes, all of them at once.

use super::{Availability, Viewer, bodied, content_links::resolved, graph_body};
use easl_desktop::{CodeHost, Kind, Link, media_file};
use gpui::{Context, Task, Window};
use std::{collections::{HashMap, hash_map::Entry}, time::Duration};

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
    fn changed(&mut self, files: Vec<(String, String)>, stamps: Vec<String>, mut reread: impl FnMut(&str) -> bool) -> bool {
        let mut changed = false;
        for (file, stamp) in files.into_iter().zip(stamps) {
            match self.seen.entry(file) {
                // A tile that is reading its file now is looked at again.
                Entry::Occupied(mut seen) => if *seen.get() != stamp && reread(&seen.key().0) {
                    seen.insert(stamp);
                    changed = true;
                },
                Entry::Vacant(seen) => drop(seen.insert(stamp)),
            }
        }
        changed
    }
}

pub(super) async fn stamps(host: &CodeHost, paths: Vec<String>) -> Option<Vec<String>> {
    if host.here() {
        return Some(smol::unblock(move || paths.iter().map(|path| {
            std::fs::metadata(path).ok()
                .and_then(|file| Some(format!("{:?} {}", file.modified().ok()?, file.len())))
                .unwrap_or_default()
        }).collect()).await);
    }
    let args: Vec<&str> = paths.iter().map(String::as_str).collect();
    let reply = host.run("look at files", SCRIPT, &args, &[], LINE * args.len(), Duration::from_secs(10)).await.ok()?;
    let lines: Vec<_> = std::str::from_utf8(&reply).ok()?.lines().map(str::to_owned).collect();
    (lines.len() == paths.len()).then_some(lines)
}

impl Viewer {
    /// An image, a code tile or a call graph is in view.
    pub(super) fn watch_files(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.file_watch.running.is_some() || !window.is_visible() {
            return;
        }
        self.file_watch.running = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok(Some((link, files))) = this.update_in(cx, |viewer, window, _| {
                    let files = viewer.watched_files(window);
                    if files.is_none() {
                        viewer.file_watch.running = None;
                    }
                    files
                }) else { return };
                let Some(host) = CodeHost::of(&link) else { return };
                let paths = files.iter().map(|(_, path)| path.clone()).collect();
                if let Some(stamps) = stamps(&host, paths).await {
                    let _ = this.update(cx, |viewer, cx| {
                        let (images, code, graphs) = (&mut viewer.images, &mut viewer.code, &mut viewer.graphs.calls);
                        let reread = |id: &str| {
                            graphs.again(id);
                            images.reread(id) && code.reread(id)
                        };
                        if viewer.file_watch.changed(files, stamps, reread) {
                            cx.notify();
                        }
                    });
                }
                cx.background_executor().timer(if host.here() { EVERY } else { EVERY_REMOTE }).await;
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
        let files: Vec<_> = scene.objects.iter()
            .filter(|object| object.kind == Kind::Image || object.live_code_source || object.calls().is_some())
            .filter(|object| object.drawable_frame().is_some_and(|frame| {
                let frame = self.camera.screen_frame(frame);
                bodied(frame, self.camera.zoom()) && graph_body(frame, self.camera.zoom()).intersects(viewport)
            }))
            .flat_map(|object| {
                let paths: Vec<_> = match object.kind {
                    Kind::Diagram => object.calls().map_or_else(Vec::new, |calls| super::call_graphs::files(calls, &scene.root).collect()),
                    Kind::Code => vec![resolved(object.title(), &scene.root).into_owned()],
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
            watch.changed(files(), stamps.map(str::to_owned).into(), |id| {
                read.push(id.to_owned());
                free
            });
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
        assert!(watch.changed(vec![("a".into(), "/new.rs".into())], vec!["2".into()], |_| true));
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
}
