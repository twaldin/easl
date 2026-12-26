//! Shows what an image or a code tile's file holds when it is saved again, and that it is gone. The
//! host does not say so: while such a tile is in view and the window is active, the viewer looks at
//! the files' times and sizes, all of them at once.

use super::{Availability, Viewer, bodied, graph_body};
use easl_desktop::{CodeHost, Kind, Link, media_file};
use gpui::{Context, Task, Window};
use std::{collections::HashMap, time::Duration};

const EVERY: Duration = Duration::from_secs(2);
/// Over SSH a look is a process on both ends.
const EVERY_REMOTE: Duration = Duration::from_secs(4);
/// One line per file: its time and size, or nothing for one that is not there. GNU, then BSD.
const SCRIPT: &str = r#"for file; do
  stat -L -c '%y %s' -- "$file" 2>/dev/null || stat -L -f '%Fm %z' -- "$file" 2>/dev/null || echo
done"#;
const LINE: usize = 128;

struct Seen {
    path: String,
    stamp: String,
}

#[derive(Default)]
pub(super) struct FileWatch {
    /// What each tile's file was at the last look. It outlives a tile's time in view, so that a
    /// file saved meanwhile shows at once.
    seen: HashMap<String, Seen>,
    link: u64,
    running: Option<Task<()>>,
}

impl FileWatch {
    /// The tiles whose file is not what it was, with their new stamps.
    fn changed(&mut self, files: Vec<(String, String)>, stamps: Vec<String>, mut reread: impl FnMut(&str) -> bool) -> bool {
        let mut changed = false;
        for ((id, path), stamp) in files.into_iter().zip(stamps) {
            match self.seen.get_mut(&id) {
                Some(seen) if seen.path == path => {
                    // A tile that is reading its file now is looked at again.
                    if seen.stamp != stamp && reread(&id) {
                        seen.stamp = stamp;
                        changed = true;
                    }
                }
                _ => drop(self.seen.insert(id, Seen { path, stamp })),
            }
        }
        changed
    }
}

async fn stamps(link: Link, paths: Vec<String>) -> Option<Vec<String>> {
    #[cfg(unix)]
    if matches!(link, Link::Socket(_)) {
        return Some(smol::unblock(move || paths.iter().map(|path| {
            std::fs::metadata(path).ok()
                .and_then(|file| Some(format!("{:?} {}", file.modified().ok()?, file.len())))
                .unwrap_or_default()
        }).collect()).await);
    }
    let host = CodeHost::of(&link)?;
    let args: Vec<&str> = paths.iter().map(String::as_str).collect();
    let reply = host.run("look at files", SCRIPT, &args, &[], LINE * args.len(), Duration::from_secs(10)).await.ok()?;
    let lines: Vec<_> = std::str::from_utf8(&reply).ok()?.lines().map(str::to_owned).collect();
    (lines.len() == paths.len()).then_some(lines)
}

impl Viewer {
    /// An image or a code tile is in view.
    pub(super) fn watch_files(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.file_watch.running.is_some() || !window.is_window_active() {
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
                let every = if CodeHost::of(&link).is_some_and(|host| host.here()) { EVERY } else { EVERY_REMOTE };
                let paths = files.iter().map(|(_, path)| path.clone()).collect();
                if let Some(stamps) = stamps(link, paths).await {
                    let _ = this.update(cx, |viewer, cx| {
                        let (images, code) = (&mut viewer.images, &mut viewer.code);
                        if viewer.file_watch.changed(files, stamps, |id| images.reread(id) && code.reread(id)) {
                            cx.notify();
                        }
                    });
                }
                cx.background_executor().timer(every).await;
            }
        }));
    }

    /// The image and code tiles in view, with their files on the board's host. None ends the watch, which
    /// the next frame that shows one starts again.
    fn watched_files(&mut self, window: &Window) -> Option<(Link, Vec<(String, String)>)> {
        if !window.is_window_active() || !matches!(self.availability, Availability::Live) {
            return None;
        }
        if self.file_watch.link != self.link {
            self.file_watch.link = self.link;
            self.file_watch.seen.clear();
        }
        let link = self.images.link.clone()?;
        let scene = self.scene.as_ref().filter(|scene| !scene.closed)?;
        let viewport = self.viewport(window);
        let files: Vec<_> = scene.objects.iter()
            .filter(|object| object.kind == Kind::Image || object.live_code_source)
            .filter(|object| object.drawable_frame().is_some_and(|frame| {
                let frame = self.camera.screen_frame(frame);
                bodied(frame, self.camera.zoom()) && graph_body(frame, self.camera.zoom()).intersects(viewport)
            }))
            .filter_map(|object| {
                let path = match object.kind {
                    Kind::Code => object.title().into(),
                    _ => media_file(object.media_path.as_deref()?)?,
                };
                Some((object.id.clone(), super::content_links::resolved(&path, &scene.root).into_owned()))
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
