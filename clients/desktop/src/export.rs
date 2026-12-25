//! Copy as Image, Save as PNG and Save Note as Markdown.
//!
//! GPUI draws only to a window on Linux, so a picture is read back from this one. For it the
//! viewer draws the selection alone, with nothing over it, at 100% or as large as fits, and puts a
//! marker at two corners of its area: the frame that shows them is the one to read.

use super::{Frame, Viewer, drawing, pixels, radius};
use crate::palette::rgb;
use easl_desktop::{BoardObject, Camera, Kind, Scene};
use gpui::{Context, Div, SharedString, Window, div, prelude::*, px};
use image::RgbaImage;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// The markers' colors, which no theme has.
const MARKERS: [u32; 2] = [0xff00ff, 0x00ff00];
const MARKER: f64 = 4.;
/// How long the tiles may take to fetch what the picture's zoom shows.
const SETTLE: Duration = Duration::from_millis(1500);
const UNREADABLE: &str = "Could not read this window's picture.";
const NO_ANSWER: &str = "The screenshot portal does not answer.";
/// How long the window waits for its picture while nothing in front of it asks the user.
const PATIENCE: Duration = Duration::from_secs(5);

pub(super) struct Picture {
    shown: HashSet<String>,
    /// Ink strokes are drawn together, not one by one.
    pub(super) ink: bool,
    /// Its area in the window.
    area: Frame,
    marked: bool,
    /// The camera that it moved to, and the one to go back to.
    moved: Option<[Camera; 2]>,
}

impl Picture {
    pub(super) fn hides(&self, id: &str) -> bool {
        !self.shown.contains(id)
    }

    /// The markers sit outside the area, at its first and its last corner.
    pub(super) fn markers(&self) -> Option<Div> {
        let Frame { x, y, w, h } = self.area;
        let marker = |x: f64, y: f64, color| div().absolute().left(pixels(x)).top(pixels(y)).size(px(MARKER as f32)).bg(rgb(color));
        self.marked.then(|| div().absolute().inset_0()
            .child(marker(x - MARKER, y - MARKER, MARKERS[0]))
            .child(marker(x + w, y + h, MARKERS[1])))
    }
}

/// What a picture of `selected` shows: a group with its members.
fn pictured(scene: &Scene, selected: impl Iterator<Item = String>) -> HashSet<String> {
    let mut left: Vec<_> = selected.collect();
    let mut shown = HashSet::new();
    while let Some(id) = left.pop() {
        if let Some(object) = scene.object(&id) {
            left.extend(object.members().iter().filter(|id| !shown.contains(*id)).cloned());
        }
        shown.insert(id);
    }
    shown
}

/// The area that `objects` cover. A drawing's stroke and an arrow's head reach out of its frame.
fn bounds<'a>(objects: impl Iterator<Item = &'a BoardObject>) -> Option<Frame> {
    objects.filter_map(|object| {
        let frame = object.drawable_frame()?;
        let room = if drawing(&object.kind) { 8. } else { 0. };
        Some([frame.x - room, frame.y - room, frame.x + frame.w + room, frame.y + frame.h + room])
    }).reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
        .map(|[x, y, right, bottom]| Frame { x, y, w: right - x, h: bottom - y })
}

/// The camera that shows `area` whole in `space` at `zoom` or more, or at the largest zoom that
/// fits, on whole pixels of a display with `scale`.
fn aim(mut camera: Camera, area: Frame, zoom: f64, space: Frame, scale: f64) -> Camera {
    let zoom = (space.w / area.w).min(space.h / area.h).min(zoom);
    let shown = camera.screen_frame(area);
    let inside = shown.x >= space.x && shown.y >= space.y
        && shown.x + shown.w <= space.x + space.w && shown.y + shown.h <= space.y + space.h;
    if !inside || camera.zoom() < zoom * 0.999 {
        camera.zoom_to(zoom, [space.x, space.y]);
        camera.center_on(area, space);
    }
    let shown = camera.screen_frame(area);
    for (offset, at) in camera.offset.iter_mut().zip([shown.x, shown.y]) {
        *offset += (at * scale).round() / scale - at;
    }
    camera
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
        && ["png", "jpg", "jpeg", "gif", "webp", "svg", "html", "md"].contains(&known.to_ascii_lowercase().as_str())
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

fn png(picture: &RgbaImage) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    picture.write_with_encoder(image::codecs::png::PngEncoder::new(&mut bytes)).ok()?;
    Some(bytes)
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
    /// Whether this window's picture can be read.
    pub(super) fn takes_pictures(cx: &gpui::App) -> bool {
        cfg!(target_os = "linux") && matches!(cx.compositor_name(), "X11" | "Wayland")
    }

    fn picture_said(&mut self, notice: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.edits.notice = Some(notice.into());
        cx.notify();
    }

    pub(super) fn picture_selection(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.picture.is_some() {
            return;
        }
        if !Self::takes_pictures(cx) {
            return self.picture_said("Pictures are available on Linux only.", cx);
        }
        let Some(scene) = self.scene.as_ref() else { return };
        let selected: Vec<_> = self.selection.objects(scene).collect();
        let Some(area) = bounds(selected.iter().copied()) else {
            return self.picture_said("Select a tile first.", cx);
        };
        let one = if let [object] = selected[..] { Some(object) } else { None };
        let name = file_name(one, "png");
        let shown = pictured(scene, selected.iter().map(|object| object.id.clone()));
        let ink = scene.objects.iter().any(|object| object.is_ink() && shown.contains(&object.id));
        let scale = f64::from(window.scale_factor());
        let space = self.navigation_viewport(window);
        let space = Frame { x: space.x + MARKER, y: space.y + MARKER, w: space.w - MARKER * 2., h: space.h - MARKER * 2. };
        if space.w < 64. || space.h < 64. {
            return self.picture_said("The window is too small for a picture.", cx);
        }
        let camera = aim(self.camera, area, 1., space, scale);
        let moved = camera.zoom() != self.camera.zoom();
        let from = self.camera;
        let area = camera.screen_frame(area);
        let corners = one.filter(|object| !drawing(&object.kind))
            .map(|object| (radius(area, object.kind == Kind::Group, camera.zoom()) * scale) as f32);
        // Whole pixels: the first corner is on one already.
        let [w, h] = [area.w, area.h].map(|side| (side * scale).round().max(1.) / scale);
        let area = Frame { w, h, ..area };
        let target = grab::Target::of(window, area, scale);
        self.picture = Some(Picture { shown, ink, area, marked: !moved, moved: Some([camera, from]) });
        self.camera = camera;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            if moved {
                let since = Instant::now();
                loop {
                    cx.background_executor().timer(Duration::from_millis(50)).await;
                    let Ok(idle) = this.update(cx, |viewer, _| viewer.previews_idle()) else { return };
                    if since.elapsed() >= SETTLE || idle && since.elapsed() >= SETTLE / 6 {
                        break;
                    }
                }
                let _ = this.update(cx, |viewer, cx| {
                    if let Some(picture) = &mut viewer.picture {
                        picture.marked = true;
                        cx.notify();
                    }
                });
            }
            let read = async {
                match target {
                    Some(target) => target.read().await,
                    None => Err(UNREADABLE),
                }
            };
            // A portal that hangs must not keep the other tiles away. While one asks the user, its
            // window is the active one.
            let silence = async {
                let mut since = Instant::now();
                while since.elapsed() < PATIENCE {
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                    match this.update_in(cx, |_, window, _| window.is_window_active()) {
                        Ok(true) => {}
                        Ok(false) => since = Instant::now(),
                        Err(_) => break,
                    }
                }
                Err(NO_ANSWER)
            };
            let picture = smol::future::or(read, silence).await;
            let _ = this.update(cx, |viewer, cx| {
                // The user may have moved the board meanwhile.
                if let Some([to, from]) = viewer.picture.take().and_then(|picture| picture.moved)
                    && to.offset == viewer.camera.offset && to.zoom() == viewer.camera.zoom()
                {
                    viewer.camera = from;
                }
                cx.notify();
            });
            let bytes = match picture {
                Ok(mut picture) => cx.background_executor().spawn(async move {
                    if let Some(radius) = corners {
                        round_corners(&mut picture, radius);
                    }
                    png(&picture).ok_or(UNREADABLE)
                }).await,
                Err(problem) => Err(problem),
            };
            let _ = this.update(cx, |viewer, cx| match bytes {
                Err(problem) => viewer.picture_said(problem, cx),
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

#[cfg(not(target_os = "linux"))]
mod grab {
    pub(super) struct Target;

    impl Target {
        pub(super) fn of(_: &gpui::Window, _: super::Frame, _: f64) -> Option<Self> {
            None
        }

        pub(super) async fn read(self) -> Result<image::RgbaImage, &'static str> {
            Err(super::UNREADABLE)
        }
    }
}

#[cfg(target_os = "linux")]
mod grab {
    use super::{Frame, MARKER, MARKERS, UNREADABLE};
    use gpui::Window;
    use image::{Rgba, RgbaImage};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use smol::stream::StreamExt as _;
    use std::{collections::HashMap, time::{Duration, Instant}};
    use x11rb::{connection::Connection as _, protocol::xproto::{ConnectionExt as _, ImageFormat, ImageOrder}};
    use zbus::zvariant::{OwnedValue, Value};

    const NO_PORTAL: &str = "No screenshot portal on this desktop.";
    const NO_SCREENSHOT: &str = "The desktop gave no screenshot.";
    const NOT_WHOLE: &str = "The screenshot does not show the whole tile.";

    /// What to read, and from which window: an area in pixels.
    pub(super) struct Target {
        window: Option<u32>,
        area: [i32; 4],
        /// The markers' side in pixels.
        marker: u32,
    }

    impl Target {
        pub(super) fn of(window: &Window, area: Frame, scale: f64) -> Option<Self> {
            let window = match HasWindowHandle::window_handle(window).ok()?.as_raw() {
                RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
                RawWindowHandle::Wayland(_) => None,
                _ => return None,
            };
            let area = [area.x, area.y, area.w, area.h].map(|side| (side * scale).round() as i32);
            Some(Self { window, area, marker: (MARKER * scale) as u32 })
        }

        pub(super) async fn read(self) -> Result<RgbaImage, &'static str> {
            match self.window {
                Some(window) => smol::unblock(move || self.x11(window)).await.ok_or(UNREADABLE),
                None => self.wayland().await,
            }
        }

        fn x11(&self, window: u32) -> Option<RgbaImage> {
            let (connection, _) = x11rb::connect(None).ok()?;
            let bits = connection.setup().pixmap_formats.iter().find(|format| format.depth >= 24)?.bits_per_pixel;
            if bits != 32 || connection.setup().image_byte_order != ImageOrder::LSB_FIRST {
                return None;
            }
            let read = |x: i32, y: i32, w: i32, h: i32| -> Option<RgbaImage> {
                let reply = connection.get_image(
                    ImageFormat::Z_PIXMAP, window, x.try_into().ok()?, y.try_into().ok()?,
                    w.try_into().ok()?, h.try_into().ok()?, !0,
                ).ok()?.reply().ok()?;
                let mut bytes = reply.data;
                // Blue comes first, and the last byte is unused.
                for pixel in bytes.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2);
                    pixel[3] = 255;
                }
                RgbaImage::from_raw(w as u32, h as u32, bytes)
            };
            let [x, y, w, h] = self.area;
            let deadline = Instant::now() + Duration::from_secs(2);
            while !read(x + w + 1, y + h + 1, 1, 1).is_some_and(|dot| is(dot.get_pixel(0, 0), MARKERS[1])) {
                if Instant::now() > deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            read(x, y, w, h)
        }

        /// A Wayland client cannot read its own window. The desktop's portal takes the screens, and
        /// may ask the user first.
        async fn wayland(self) -> Result<RgbaImage, &'static str> {
            // Nothing says when the compositor shows the frame with the markers.
            smol::Timer::after(Duration::from_millis(250)).await;
            let shot = portal().await?;
            let size = [self.area[2], self.area[3]].map(|side| side as f32);
            smol::unblock(move || cut(&shot, size, self.marker)).await.ok_or(NOT_WHOLE)
        }
    }

    fn is(pixel: &Rgba<u8>, color: u32) -> bool {
        // A compositor with a color profile shows it a little off.
        let near = |shift: u32, value: u8| value.abs_diff((color >> shift) as u8) < 48;
        near(16, pixel.0[0]) && near(8, pixel.0[1]) && near(0, pixel.0[2])
    }

    /// The area between the two markers of `shot`, a picture of the screens at whatever scale: the
    /// pair with the proportions of `size`. None if two are: the other may be another window's.
    pub(super) fn cut(shot: &RgbaImage, size: [f32; 2], marker: u32) -> Option<RgbaImage> {
        let (width, height) = shot.dimensions();
        // Smaller where a screen has a smaller scale than the window's.
        let side = (marker / 2).max(2);
        let solid = |x: u32, y: u32, color| {
            x + side <= width && y + side <= height
                && (0..side).all(|dy| (0..side).all(|dx| is(shot.get_pixel(x + dx, y + dy), color)))
        };
        let mut corners = [Vec::new(), Vec::new()];
        for (x, y, pixel) in shot.enumerate_pixels() {
            for (corners, color) in corners.iter_mut().zip(MARKERS) {
                let starts = is(pixel, color)
                    && (x == 0 || !is(shot.get_pixel(x - 1, y), color))
                    && (y == 0 || !is(shot.get_pixel(x, y - 1), color));
                if starts && corners.len() < 64 && solid(x, y, color) {
                    corners.push([x, y]);
                }
            }
        }
        let end = |from: [u32; 2]| {
            let run = |step: [u32; 2]| (0..64).take_while(|by| {
                let [x, y] = [from[0] + step[0] * by, from[1] + step[1] * by];
                x < width && y < height && is(shot.get_pixel(x, y), MARKERS[0])
            }).count() as u32;
            [from[0] + run([1, 0]), from[1] + run([0, 1])]
        };
        let [first, last] = corners;
        let pairs = first.into_iter().map(end).flat_map(|from| last.iter().map(move |to| (from, *to)));
        let areas: Vec<_> = pairs.filter_map(|([x, y], to)| {
            let [w, h] = [to[0].checked_sub(x)?, to[1].checked_sub(y)?];
            let [across, down] = [w as f32 / size[0], h as f32 / size[1]];
            // Off by a pixel or two where the scales do not divide. No screen shows a third of a
            // window's pixels.
            let off = (across - down).abs();
            (off <= 2. / size[0].min(size[1]) * across.max(1.) && across > 0.3).then_some((off, [x, y, w, h]))
        }).collect();
        let (_, area) = areas.iter().min_by(|a, b| a.0.total_cmp(&b.0))?;
        // A blurred edge can start twice.
        if areas.iter().any(|(_, other)| other.iter().zip(area).any(|(a, b)| a.abs_diff(*b) > side)) {
            return None;
        }
        let [x, y, w, h] = *area;
        Some(image::imageops::crop_imm(shot, x, y, w, h).to_image())
    }

    async fn portal() -> Result<RgbaImage, &'static str> {
        const PORTAL: &str = "org.freedesktop.portal.Desktop";
        async fn ask() -> zbus::Result<(u32, HashMap<String, OwnedValue>)> {
            let connection = zbus::Connection::session().await?;
            let token = format!("easl{}", std::process::id());
            let sender = connection.unique_name().ok_or(zbus::Error::InvalidReply)?.trim_start_matches(':').replace('.', "_");
            // Listened to before the call, as the answer can come before the call's own reply.
            let request = zbus::Proxy::new(
                &connection, PORTAL, format!("/org/freedesktop/portal/desktop/request/{sender}/{token}"),
                "org.freedesktop.portal.Request",
            ).await?;
            let mut responses = request.receive_signal("Response").await?;
            let options = HashMap::from([("handle_token", Value::from(token.as_str())), ("interactive", Value::from(false))]);
            connection.call_method(
                Some(PORTAL), "/org/freedesktop/portal/desktop", Some("org.freedesktop.portal.Screenshot"),
                "Screenshot", &("", options),
            ).await?;
            responses.next().await.ok_or(zbus::Error::InvalidReply)?.body().deserialize()
        }

        let (refused, about) = ask().await.map_err(|err| {
            eprintln!("screenshot portal: {err}");
            NO_PORTAL
        })?;
        let uri = about.get("uri").filter(|_| refused == 0)
            .and_then(|uri| String::try_from(uri.try_clone().ok()?).ok()).ok_or(NO_SCREENSHOT)?;
        smol::unblock(move || {
            let file = easl_desktop::media_file(&uri)?;
            let bytes = std::fs::read(&*file).ok()?;
            // The portal wrote it for this request alone, with all that was on the screens.
            let _ = std::fs::remove_file(&*file);
            Some(image::load_from_memory(&bytes).ok()?.into_rgba8())
        }).await.ok_or(NO_SCREENSHOT)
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

    #[test]
    fn a_picture_shows_the_whole_area_at_full_size_or_as_large_as_fits() {
        let space = Frame { x: 4., y: 4., w: 1000., h: 700. };
        for (area, zoom) in [
            (Frame { x: 5000.3, y: -80.7, w: 600., h: 400. }, 1.),
            (Frame { x: 0., y: 0., w: 4000., h: 700. }, 0.25),
        ] {
            let mut from = Camera::default();
            from.zoom_to(0.4, [0., 0.]);
            let camera = aim(from, area, 1., space, 1.5);
            assert_eq!(camera.zoom(), zoom);
            let shown = camera.screen_frame(area);
            assert!(shown.x > 3. && shown.y > 3. && shown.x + shown.w < 1005. && shown.y + shown.h < 705.);
            assert!(((shown.x * 1.5).round() - shown.x * 1.5).abs() < 1e-6);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_picture_of_all_screens_is_cut_to_the_marked_area_at_the_screens_scale() {
        use image::Rgba;

        let mut shot = RgbaImage::from_pixel(400, 300, Rgba([20, 20, 20, 255]));
        let mut paint = |x: u32, y: u32, w: u32, h: u32, color: [u8; 3]| {
            for (x, y) in (y..y + h).flat_map(|y| (x..x + w).map(move |x| (x, y))) {
                shot.put_pixel(x, y, Rgba([color[0], color[1], color[2], 255]));
            }
        };
        // The window's 100 by 60 area at 1.5 times its pixels, with a green of its own in it and
        // another window's before it.
        paint(10, 10, 6, 6, [0, 255, 0]);
        paint(94, 74, 6, 6, [250, 10, 245]);
        paint(100, 80, 150, 90, [200, 120, 40]);
        paint(120, 90, 20, 20, [0, 255, 0]);
        paint(250, 170, 6, 6, [10, 250, 5]);
        let cut = grab::cut(&shot, [100., 60.], 4).unwrap();
        assert_eq!(cut.dimensions(), (150, 90));
        assert_eq!(cut.get_pixel(0, 0).0, [200, 120, 40, 255]);
        assert_eq!(cut.get_pixel(149, 89).0, [200, 120, 40, 255]);
        assert!(grab::cut(&shot, [100., 200.], 4).is_none());

        // Another window saves its own picture.
        let mut both = RgbaImage::from_pixel(800, 300, Rgba([20, 20, 20, 255]));
        image::imageops::replace(&mut both, &shot, 0, 0);
        assert!(grab::cut(&both, [100., 60.], 4).is_some());
        image::imageops::replace(&mut both, &shot, 400, 0);
        assert!(grab::cut(&both, [100., 60.], 4).is_none(), "one of two windows was picked");
    }
}
