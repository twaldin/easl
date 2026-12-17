use super::{CanvasHit, PREVIEW_HEIGHT, Tool, Viewer, image_body, image_tiles, titled, xy};
use crate::answering::typed_key;
use easl_desktop::browser_surface::{Picture, stream};
use easl_desktop::{BoardObject, Frame, Kind, Link, Scene};
use gpui::{
    Canvas, Context, KeyDownEvent, Keystroke, Modifiers, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ScrollDelta, ScrollEvent, TouchPhase, Window, px,
};
use serde_json::{Value, json};
use smol::channel::{self, Receiver, Sender};
use std::collections::HashMap;

const STREAMS: usize = 4;
const INPUTS: usize = 256;
const DISPLAY_EDGE: f64 = 1280.;

#[derive(Default)]
pub(super) struct Browsers {
    pub(super) link: Option<Link>,
    scope: Option<(u64, u64)>,
    next: u64,
    jobs: [Option<Job>; STREAMS],
    failed: HashMap<String, Option<String>>,
    drawers: Vec<(String, String)>,
    typing: Option<u64>,
    drag: Option<Drag>,
    space: bool,
    #[cfg(target_os = "linux")]
    releases: HashMap<u8, (u64, Value)>,
}

struct Job {
    ticket: u64,
    id: String,
    drawer: Option<String>,
    input: Option<Sender<Value>>,
    picture: Option<Picture>,
    done: Receiver<()>,
}

impl Job {
    fn shows(&self, object: &BoardObject) -> bool {
        self.input.is_some() && self.id == object.id && self.drawer == object.drawing_machine
    }

    fn clear_picture(&mut self, window: &mut Window) -> bool {
        self.picture.take().is_some_and(|picture| {
            let _ = window.drop_image(picture.image);
            true
        })
    }

    fn cancel(&mut self) {
        if let Some(input) = self.input.take() {
            input.close();
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Target {
    ticket: u64,
    fit: Frame,
    size: [f64; 2],
}

pub(super) struct Wheel {
    ticket: u64,
    point: [f64; 2],
    phase: WheelPhase,
}

enum WheelPhase {
    Touch,
    Released,
    Momentum,
}

struct Drag {
    target: Target,
    last: [f64; 2],
    clicks: usize,
}

fn fit(body: Frame, [w, h]: [f64; 2]) -> Frame {
    let scale = (body.w / w).min(body.h / h);
    let (w, h) = (w * scale, h * scale);
    Frame {
        x: body.x + (body.w - w) / 2.,
        y: body.y + (body.h - h) / 2.,
        w,
        h,
    }
}

impl Target {
    fn point(self, [x, y]: [f64; 2]) -> [f64; 2] {
        [
            ((x - self.fit.x) / self.fit.w).clamp(0., 1.) * self.size[0],
            ((y - self.fit.y) / self.fit.h).clamp(0., 1.) * self.size[1],
        ]
    }

    fn mouse(self, action: &str, at: [f64; 2], clicks: usize, modifiers: Modifiers) -> Value {
        let [x, y] = self.point(at);
        json!({"kind":"mouse", "action":action, "x":x, "y":y, "clicks":clicks.max(1), "mods":mods(modifiers)})
    }

    pub(super) fn wheel(self, at: [f64; 2]) -> Wheel {
        Wheel {
            ticket: self.ticket,
            point: self.point(at),
            phase: WheelPhase::Touch,
        }
    }
}

pub(super) fn body(frame: Frame, zoom: f64) -> Option<Frame> {
    if !titled(frame, zoom) || frame.h < PREVIEW_HEIGHT {
        return None;
    }
    let mut body = image_body(frame);
    body.x += frame.x;
    body.y += frame.y;
    Some(body)
}

pub(super) fn scale(object: &BoardObject, body: Frame, density: f32) -> f64 {
    ((body.w.max(body.h) * f64::from(density)).min(DISPLAY_EDGE)
        / object.frame.w.max(object.frame.h).max(1.))
    .min(2.)
}

impl Browsers {
    pub(super) fn sync(&mut self, scope: Option<(u64, u64)>, window: &mut Window) {
        if self.scope != scope {
            self.scope = scope;
            self.failed.clear();
            self.drawers.clear();
            self.blur();
            for job in self.jobs.iter_mut().flatten() {
                job.cancel();
                job.clear_picture(window);
            }
        }
    }

    pub(super) fn prune(&mut self, scene: &Scene) {
        self.failed.retain(|id, _| {
            scene
                .object(id)
                .is_some_and(|object| object.kind == Kind::Browser)
        });
    }

    pub(super) fn drawers(&mut self, next: Vec<(String, String)>, window: &mut Window) -> bool {
        let changed = |drawer: &Option<String>| {
            drawer.as_ref().is_some_and(|drawer| {
                let for_drawer = |row: &&(String, String)| row.0 == *drawer;
                next.iter().any(|(identity, _)| identity == drawer)
                    && !next
                        .iter()
                        .filter(for_drawer)
                        .eq(self.drawers.iter().filter(for_drawer))
            })
        };
        let count = self.failed.len();
        self.failed.retain(|_, drawer| !changed(drawer));
        let mut redraw = self.failed.len() != count;
        for job in self.jobs.iter_mut().flatten() {
            if changed(&job.drawer) && job.input.is_some() {
                job.cancel();
                job.clear_picture(window);
                redraw = true;
            }
        }
        self.drawers = next;
        if redraw
            && self
                .typing
                .is_some_and(|ticket| self.active(ticket).is_none())
        {
            self.blur();
        }
        redraw
    }

    pub(super) fn retry(&mut self) -> bool {
        let retry = !self.failed.is_empty();
        self.failed.clear();
        retry
    }

    pub(super) fn visible(
        &mut self,
        board: &str,
        visible: &[(&BoardObject, f64)],
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) {
        if self.scope.is_none() {
            return;
        }
        for job in self.jobs.iter_mut().flatten() {
            if job.input.is_some() && !visible.iter().any(|(object, _)| job.shows(object)) {
                job.cancel();
                job.clear_picture(window);
            }
        }
        if self
            .typing
            .is_some_and(|ticket| self.active(ticket).is_none())
        {
            self.blur();
        }
        for &(object, scale) in visible.iter().rev() {
            let Some(slot) = self.jobs.iter().position(Option::is_none) else {
                break;
            };
            if self.failed.get(&object.id) == Some(&object.drawing_machine)
                || self.jobs.iter().flatten().any(|job| job.id == object.id)
            {
                continue;
            }
            self.start(slot, board, object, scale, window, cx);
        }
    }

    fn start(
        &mut self,
        slot: usize,
        board: &str,
        object: &BoardObject,
        scale: f64,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) {
        let Some(link) = self.link.clone() else {
            return;
        };
        let board = board.to_owned();
        let id = object.id.clone();
        let (input, receive) = channel::bounded(INPUTS);
        let (send, pictures) = channel::bounded(1);
        let (finish, done) = channel::bounded::<()>(1);
        self.next += 1;
        self.jobs[slot] = Some(Job {
            ticket: self.next,
            id: object.id.clone(),
            drawer: object.drawing_machine.clone(),
            input: Some(input),
            picture: None,
            done,
        });
        cx.background_executor()
            .spawn(async move {
                let _ = stream(&link, &board, &id, scale, receive, send.clone()).await;
                drop(finish);
            })
            .detach();
        cx.spawn_in(window, async move |viewer, cx| {
            while let Ok(picture) = pictures.recv().await {
                if viewer
                    .update_in(cx, |viewer, window, cx| {
                        let job = viewer.browsers.jobs[slot].as_mut().unwrap();
                        if job.input.is_some() && !picture.painted.is_closed() {
                            job.clear_picture(window);
                            job.picture = Some(picture);
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                let browsers = &mut viewer.browsers;
                let mut job = browsers.jobs[slot].take().unwrap();
                if job.input.is_some() {
                    browsers
                        .failed
                        .insert(std::mem::take(&mut job.id), job.drawer.take());
                }
                let shown = job.clear_picture(window);
                if browsers.typing == Some(job.ticket) {
                    browsers.blur();
                }
                if shown || browsers.scope.is_some() {
                    // This slot may have been keeping another visible browser waiting.
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        let jobs = self.jobs.each_mut().map(|job| {
            job.as_mut().map(|job| {
                job.cancel();
                job.done.clone()
            })
        });
        async move {
            for done in jobs.into_iter().flatten() {
                let _ = done.recv().await;
            }
        }
    }

    fn active(&self, ticket: u64) -> Option<&Job> {
        self.jobs
            .iter()
            .flatten()
            .find(|job| job.ticket == ticket && job.input.is_some())
    }

    fn picture(&self, object: &BoardObject) -> Option<(&Job, &Picture)> {
        let job = self.jobs.iter().flatten().find(|job| job.shows(object))?;
        Some((job, job.picture.as_ref()?))
    }

    pub(super) fn paint(&self, object: &BoardObject, body: Frame) -> Option<Canvas<()>> {
        let (_, picture) = self.picture(object)?;
        let painted = picture.painted.clone();
        Some(image_tiles::paint_presented(
            picture.image.clone(),
            body,
            move || {
                let _ = painted.try_send(());
                painted.close();
            },
        ))
    }

    fn send(&self, ticket: u64, event: Value) -> bool {
        let Some(input) = self.active(ticket).and_then(|job| job.input.as_ref()) else {
            return false;
        };
        if input.try_send(event).is_ok() {
            true
        } else {
            // Never leave the host with half of a click or key chord after queue overflow.
            input.close();
            false
        }
    }

    fn typing_ticket(&self, single: Option<&str>) -> Option<u64> {
        let ticket = self.typing?;
        (self.active(ticket).map(|job| job.id.as_str()) == single && single.is_some())
            .then_some(ticket)
    }

    pub(super) fn typing(&self, single: Option<&str>) -> bool {
        self.typing_ticket(single).is_some()
    }

    pub(super) fn blur(&mut self) -> bool {
        self.space = false;
        #[cfg(target_os = "linux")]
        self.releases.clear();
        if let Some(Drag {
            target,
            last,
            clicks,
        }) = self.drag.take()
        {
            self.send(
                target.ticket,
                target.mouse("up", last, clicks, Modifiers::default()),
            );
        }
        if let Some(ticket) = self.typing.take() {
            self.send(ticket, json!({"kind":"focus", "on":false}));
            true
        } else {
            false
        }
    }

    pub(super) fn wheel(&self, wheel: &mut Wheel, event: &ScrollEvent) {
        let [x, y] = wheel.point;
        let [dx, dy] = xy(event.delta.pixel_delta(px(1.)));
        let precise = matches!(event.delta, ScrollDelta::Pixels(_));
        let (phase, inertial) = if precise {
            match event.touch_phase {
                TouchPhase::Started => (1, 0),
                TouchPhase::Moved => match wheel.phase {
                    WheelPhase::Touch => (4, 0),
                    WheelPhase::Released => {
                        wheel.phase = WheelPhase::Momentum;
                        (0, 1)
                    }
                    WheelPhase::Momentum => (0, 4),
                },
                TouchPhase::Ended => {
                    wheel.phase = WheelPhase::Released;
                    (8, 0)
                }
                TouchPhase::Cancelled => (16, 0),
            }
        } else {
            if dx == 0. && dy == 0. {
                return;
            }
            (0, 0)
        };
        self.send(
            wheel.ticket,
            json!({"kind":"scroll", "x":x, "y":y, "dx":dx, "dy":dy,
            "precise":precise, "phase":phase, "momentum":inertial, "mods":mods(event.modifiers)}),
        );
    }
}

impl Viewer {
    pub(super) fn browser_at(&self, position: [f64; 2], in_image: bool) -> Option<Target> {
        if !matches!(self.availability, super::Availability::Live)
            || !self
                .browsers
                .jobs
                .iter()
                .flatten()
                .any(|job| job.picture.is_some())
        {
            return None;
        }
        let scene = self.scene.as_ref()?;
        let moved = self.edits.preview();
        let object = Self::object_at(
            scene,
            self.camera,
            CanvasHit::Select { shapes: false },
            moved,
            position,
        )?;
        let (job, picture) = self.browsers.picture(object)?;
        let frame = moved.map_or(object.frame, |moved| moved.shown(object, object.frame));
        let frame = self.camera.screen_frame(frame);
        if in_image
            && self.selection.single() == Some(&object.id)
            && !self.browsers.typing(Some(&object.id))
            && !self.edits.busy()
            && self.edit_scene().is_some()
            && super::Handle::at(frame, position).is_some()
        {
            return None;
        }
        let body = body(frame, self.camera.zoom())?;
        let raster = picture.image.size(0);
        let fit = fit(
            body,
            [f64::from(raster.width.0), f64::from(raster.height.0)],
        );
        (if in_image { fit } else { body })
            .contains(position)
            .then_some(Target {
                ticket: job.ticket,
                fit,
                size: picture.size,
            })
    }

    pub(super) fn browser_press(&mut self, event: &MouseDownEvent) -> bool {
        if self.space_down {
            self.browsers.space = false;
            return false;
        }
        let at = xy(event.position);
        if self.tool == Tool::Select
            && !self.drawer
            && !event.modifiers.shift
            && let Some(target) = self.browser_at(at, true)
            && self.browsers.send(
                target.ticket,
                target.mouse("down", at, event.click_count, event.modifiers),
            )
        {
            if self.browsers.typing != Some(target.ticket) {
                self.browsers.blur();
                let id = &self.browsers.active(target.ticket).unwrap().id;
                self.selection.select(id);
                self.browsers.typing = Some(target.ticket);
                self.browsers
                    .send(target.ticket, json!({"kind":"focus", "on":true}));
            }
            self.drag = None;
            self.browsers.drag = Some(Drag {
                target,
                last: at,
                clicks: event.click_count,
            });
            true
        } else {
            self.browsers.blur();
            false
        }
    }

    pub(super) fn browser_move(&mut self, event: &MouseMoveEvent, window: &Window) -> bool {
        let at = xy(event.position);
        if let Some(drag) = &mut self.browsers.drag {
            let target = drag.target;
            let clicks = drag.clicks;
            drag.last = at;
            let action = if event.dragging() {
                "drag"
            } else {
                self.browsers.drag = None;
                "up"
            };
            self.browsers.send(
                target.ticket,
                target.mouse(action, at, clicks, event.modifiers),
            );
            return true;
        }
        if self.tool == Tool::Select
            && self.drag.is_none()
            && !self.space_down
            && !self.drawer
            && !self.dialogs().into_iter().any(|open| open)
            && self.viewport(window).contains(at)
            && let Some(target) = self.browser_at(at, true)
        {
            self.browsers
                .send(target.ticket, target.mouse("move", at, 1, event.modifiers));
        }
        false
    }

    pub(super) fn browser_release(&mut self, event: &MouseUpEvent) -> bool {
        if let Some(Drag { target, clicks, .. }) = self.browsers.drag.take() {
            self.browsers.send(
                target.ticket,
                target.mouse("up", xy(event.position), clicks, event.modifiers),
            );
            true
        } else {
            false
        }
    }

    pub(super) fn browser_key(
        &mut self,
        event: &KeyDownEvent,
        held: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(ticket) = self.browser_typing(window) else {
            return false;
        };
        cx.stop_propagation();
        let stroke = typed_key(event);
        if crate::terminal::release_focus(&stroke) {
            self.browsers.blur();
            self.latch_key();
            cx.notify();
        } else if super::shortcut(&stroke) == Some("space") {
            // A click while Space is down turns this into a canvas drag, not page text.
            self.space_down = true;
            if !held {
                self.browsers.space = true;
            }
        } else {
            self.browser_space_up();
            if let Some(event) = key(&stroke, true, held)
                && self.browsers.send(ticket, event)
            {
                #[cfg(target_os = "linux")]
                if let Some(up) = key(&stroke, false, false)
                    && let Some(code) = self
                        .keys
                        .as_mut()
                        .and_then(crate::keyboard::X11Keys::watch_last_release)
                {
                    self.browsers.releases.insert(code, (ticket, up));
                }
            }
        }
        true
    }

    pub(super) fn browser_key_up(&mut self, stroke: &Keystroke, window: &Window) {
        if stroke.key == "space" && self.browser_space_up() {
            return;
        }
        #[cfg(target_os = "linux")]
        if self.keys.is_some() {
            return;
        }
        if let Some(ticket) = self.browser_typing(window)
            && super::shortcut(stroke) != Some("space")
            && let Some(event) = key(stroke, false, false)
        {
            self.browsers.send(ticket, event);
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn browser_releases(&mut self) {
        let typing = self.browsers.typing_ticket(self.selection.single());
        while let Some(code) = self
            .keys
            .as_mut()
            .and_then(crate::keyboard::X11Keys::pop_release)
        {
            if let Some((ticket, up)) = self.browsers.releases.remove(&code)
                && typing == Some(ticket)
            {
                self.browsers.send(ticket, up);
            }
        }
    }

    pub(super) fn browser_space_up(&mut self) -> bool {
        if !std::mem::take(&mut self.browsers.space) {
            return false;
        }
        if let Some(ticket) = self.browsers.typing_ticket(self.selection.single()) {
            let key = Keystroke {
                key: "space".into(),
                modifiers: Modifiers::default(),
                key_char: None,
            };
            for down in [true, false] {
                if let Some(event) = self::key(&key, down, false) {
                    self.browsers.send(ticket, event);
                }
            }
        }
        true
    }

    fn browser_typing(&self, window: &Window) -> Option<u64> {
        if self.drawer
            || !window.is_window_active()
            || !self.keyboard.is_focused(window)
            || self.dialogs().into_iter().any(|open| open)
        {
            return None;
        }
        self.browsers.typing_ticket(self.selection.single())
    }
}

fn mods(m: Modifiers) -> u32 {
    u32::from(m.shift) << 17
        | u32::from(m.control) << 18
        | u32::from(m.alt) << 19
        | u32::from(m.platform) << 20
        | u32::from(m.function) << 23
}

fn key(stroke: &Keystroke, down: bool, repeat: bool) -> Option<Value> {
    // The drawer synthesizes NSEvents, so codes are macOS virtual key codes on every viewer OS.
    let name = stroke.key.as_str();
    let (code, plain) = match name {
        "space" => (49, " "),
        "enter" => (36, "\r"),
        "tab" => (48, "\t"),
        "escape" => (53, "\u{1b}"),
        "backspace" => (51, "\u{7f}"),
        "delete" => (117, "\u{f728}"),
        "left" => (123, "\u{f702}"),
        "right" => (124, "\u{f703}"),
        "down" => (125, "\u{f701}"),
        "up" => (126, "\u{f700}"),
        "home" => (115, "\u{f729}"),
        "end" => (119, "\u{f72b}"),
        "pageup" => (116, "\u{f72c}"),
        "pagedown" => (121, "\u{f72d}"),
        _ => {
            const KEYS: &[u8] = b"asdfhgzxcv\0bqwerty123465=97-80]ou[ip\0lj'k;\\,/nm.";
            if let Some(code) = name
                .as_bytes()
                .first()
                .filter(|_| name.len() == 1)
                .and_then(|byte| {
                    KEYS.iter()
                        .position(|key| *key == byte.to_ascii_lowercase())
                })
            {
                (code, name)
            } else {
                let text = stroke.key_char.as_deref().filter(|text| !text.is_empty())?;
                return (down && !stroke.modifiers.control && !stroke.modifiers.platform)
                    .then(|| json!({"kind":"text", "text":text}));
            }
        }
    };
    Some(
        json!({"kind":"key", "action":if down {"down"} else {"up"}, "code":code,
        "chars":stroke.key_char.as_deref().unwrap_or(plain), "plain":plain, "repeat":repeat, "mods":mods(stroke.modifiers)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn visibility_and_board_scope_stop_only_the_streams_that_left() {
        gpui_platform::headless().run(|cx| {
            let window = cx
                .open_window(gpui::WindowOptions::default(), |window, cx| {
                    super::super::open(
                        crate::Launch {
                            source: crate::Source::Reply(Default::default()),
                            board: Some("brd_preview".into()),
                            no_recent: true,
                        },
                        window,
                        cx,
                    )
                })
                .unwrap();
            window
                .update(cx, |_, window, cx| {
                    let mut browsers = Browsers::default();
                    browsers.sync(Some((1, 1)), window);
                    let [(visible, _visible_done), (hidden, _hidden_done)] =
                        ["obj_visible", "obj_hidden"].map(|id| {
                            let (input, events) = channel::bounded(1);
                            let (finish, done) = channel::bounded(1);
                            let slot = browsers.jobs.iter_mut().find(|job| job.is_none()).unwrap();
                            browsers.next += 1;
                            *slot = Some(Job {
                                ticket: browsers.next,
                                id: id.into(),
                                drawer: None,
                                input: Some(input),
                                picture: None,
                                done,
                            });
                            (events, finish)
                        });
                    let tile: BoardObject = serde_json::from_str(
                        r#"{
                        "id": "obj_visible", "type": "browser", "rev": 1, "z": 0,
                        "frame": {"x": 0, "y": 0, "w": 250, "h": 100}, "props": {}
                    }"#,
                    )
                    .unwrap();

                    browsers.visible("brd_preview", &[(&tile, 1.)], window, cx);
                    assert!(
                        hidden.is_closed(),
                        "an offscreen stream still accepts input"
                    );
                    assert!(!visible.is_closed(), "panning stopped a visible stream");

                    browsers.sync(Some((1, 2)), window);
                    assert!(
                        visible.is_closed(),
                        "the previous board still accepts input"
                    );

                    browsers.failed.insert(tile.id, Some("mch_drawer".into()));
                    assert!(
                        !browsers.drawers(vec![("mch_unrelated".into(), "cli_new".into())], window)
                    );
                    assert!(
                        browsers.drawers(vec![("mch_drawer".into(), "cli_new".into())], window)
                    );
                    assert!(
                        !browsers.retry(),
                        "a recovered drawer is still marked unavailable"
                    );
                })
                .unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[test]
    fn key_events_require_the_single_selected_typing_stream() {
        let mut tiles = Browsers::default();
        let (input, events) = channel::bounded(2);
        let (_finish, done) = channel::bounded(1);
        tiles.jobs[0] = Some(Job {
            ticket: 1,
            id: "obj_page".into(),
            drawer: None,
            input: Some(input),
            picture: None,
            done,
        });
        assert_eq!(tiles.typing_ticket(Some("obj_page")), None);
        tiles.typing = Some(1);
        assert_eq!(tiles.typing_ticket(None), None);
        assert_eq!(tiles.typing_ticket(Some("obj_other")), None);
        let ticket = tiles.typing_ticket(Some("obj_page")).unwrap();
        let keystroke = Keystroke {
            key: "a".into(),
            modifiers: Modifiers::default(),
            key_char: Some("A".into()),
        };
        assert!(tiles.send(ticket, key(&keystroke, true, false).unwrap()));
        assert_eq!(
            events.try_recv().unwrap(),
            json!({"kind":"key", "action":"down", "code":0, "plain":"a", "chars":"A", "mods":0, "repeat":false})
        );
        tiles.jobs[0].as_mut().unwrap().cancel();
        assert_eq!(tiles.typing_ticket(Some("obj_page")), None);
    }

    #[test]
    fn pointer_uses_page_coordinates_inside_the_letterbox() {
        let fit = fit(
            Frame {
                x: 20.,
                y: 40.,
                w: 600.,
                h: 400.,
            },
            [300., 100.],
        );
        let target = Target {
            ticket: 1,
            fit,
            size: [900., 300.],
        };
        assert_eq!(target.point([320., 240.]), [450., 150.]);
        assert_eq!(target.point([0., 600.]), [0., 300.]);
    }
}
