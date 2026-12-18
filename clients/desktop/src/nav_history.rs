use easl_desktop::{BoardObject, Camera, Frame, Scene};
use gpui::Modifiers;
use std::{borrow::Cow, collections::VecDeque};

const TARGET_BYTES: usize = 1024;
const BACK_LIMIT: usize = 64;
const MARGIN: f64 = 20.;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Target<'a> {
    Id(Cow<'a, str>),
    Key(Cow<'a, str>),
}

impl<'a> Target<'a> {
    pub(super) fn note(url: &'a str) -> Option<Self> {
        let (id, raw) = if let Some(raw) = url.strip_prefix("easl:object/") {
            (true, raw)
        } else {
            (false, url.strip_prefix("easl:key/")?)
        };
        if raw.len() > 3 * TARGET_BYTES || raw.contains(['/', '?', '#'])
            || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return None;
        }
        let value = if raw.contains('%') {
            let mut bytes = raw.bytes();
            let mut decoded = Vec::with_capacity(raw.len().min(TARGET_BYTES));
            while let Some(byte) = bytes.next() {
                decoded.push(if byte == b'%' {
                    let hi = char::from(bytes.next()?).to_digit(16)?;
                    let lo = char::from(bytes.next()?).to_digit(16)?;
                    (hi * 16 + lo) as u8
                } else {
                    byte
                });
                if decoded.len() > TARGET_BYTES {
                    return None;
                }
            }
            Cow::Owned(String::from_utf8(decoded).ok()?)
        } else {
            Cow::Borrowed(raw)
        };
        if value.is_empty() || value.len() > TARGET_BYTES || value.contains('\0') {
            return None;
        }
        Some(if id { Self::Id(value) } else { Self::Key(value) })
    }

    pub(super) fn resolve<'s>(
        &self,
        scene: &'s Scene,
        source: &str,
    ) -> Result<&'s BoardObject, &'static str> {
        if scene.closed || scene.object(source).is_none() {
            return Err("The source board is not open.");
        }
        let object = match self {
            Self::Id(id) => scene.object(id),
            Self::Key(key) => {
                let mut matches = scene.on_board().filter(|o| o.key.as_deref() == Some(key.as_ref()));
                let first = matches.next();
                if matches.next().is_some() {
                    return Err("More than one object on this board has that key.");
                }
                first
            }
        }
        .ok_or("Object not found on this board.")?;
        if object.archived() {
            return Err("The linked object is hidden.");
        }
        Ok(object)
    }
}

#[derive(Default)]
pub(super) struct History(VecDeque<(Camera, Option<String>)>);

impl History {
    pub(super) fn show(&mut self, camera: &mut Camera, frame: Frame, viewport: Frame, selected: Option<&str>) {
        let room = |extent: f64| extent - (2. * MARGIN).min(extent / 2.);
        if viewport.w <= 0. || viewport.h <= 0. {
            return;
        }
        let (w, h) = (room(viewport.w), room(viewport.h));
        let x = viewport.x + (viewport.w - w) / 2.;
        let y = viewport.y + (viewport.h - h) / 2.;
        let shown = camera.screen_frame(frame);
        if shown.x >= x && shown.x + shown.w <= x + w && shown.y >= y && shown.y + shown.h <= y + h {
            return;
        }
        if self.0.len() == BACK_LIMIT {
            self.0.pop_front();
        }
        self.0.push_back((*camera, selected.map(str::to_owned)));
        if shown.w > w || shown.h > h {
            camera.zoom_to((w / frame.w).min(h / frame.h).min(1.), [x, y]);
        }
        camera.center_on(frame, viewport);
    }

    pub(super) fn back(&mut self, camera: &mut Camera, anchor: [f64; 2]) -> Option<Option<String>> {
        let (mut previous, selected) = self.0.pop_back()?;
        previous.set_expanded_zoom(camera.expanded_zoom(), anchor);
        *camera = previous;
        Some(selected)
    }

    pub(super) fn can_back(&self) -> bool {
        !self.0.is_empty()
    }

    pub(super) fn shortcut(key: &str, mods: Modifiers) -> bool {
        let (primary, other) = if cfg!(target_os = "macos") {
            (mods.platform, mods.control)
        } else {
            (mods.control, mods.platform)
        };
        key == "[" && primary && !other && !mods.shift && !mods.alt && !mods.function
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn note_targets_decode_once_and_reject_malformed_urls() {
        assert_eq!(Target::note("easl:key/team%2f%23%E2%98%83%3F+%2520"), Some(Target::Key("team/#☃?+%20".into())));
        assert_eq!(Target::note("easl:object/obj_page"), Some(Target::Id("obj_page".into())));
        assert_eq!(Target::note("easl:key/a%20b"), Some(Target::Key("a b".into())));
        for url in ["easl:key/", "easl:key/%", "easl:key/%FF", "easl:key/%00", "easl:key/a?zoom=2", "easl:key/a#b", "easl:key/a/b", "easl:key/a b", "easl://brd_other/obj_page", "https://example.com/"] {
            assert_eq!(Target::note(url), None, "{url}");
        }
        assert!(Target::note(&format!("easl:key/{}", "%41".repeat(1024))).is_some());
        assert!(Target::note(&format!("easl:key/{}", "é".repeat(513))).is_none());
    }

    #[test]
    fn resolves_only_on_open_source_board_and_refuses_ambiguous_or_hidden_targets() {
        let scene = |closed, duplicate| {
            let object = |id, kind, props| json!({"id":id,"type":kind,"frame":{"x":0,"y":0,"w":100,"h":100},"z":0,"rev":1,"props":props});
            let mut objects = vec![
                object("obj_source", "note", json!({})),
                object("obj_dest", "note", json!({"key":"team/dest"})),
                object("obj_hidden", "question", json!({"archived":true})),
            ];
            if duplicate {
                objects.push(object("obj_duplicate", "note", json!({"key":"team/dest"})));
            }
            let snapshot = json!({"board":"brd_here","root":"/repo","revision":1,"closed":closed,"objects":objects});
            Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
        };
        let open = scene(false, false);
        let link = Target::note("easl:key/team%2Fdest").unwrap();
        assert_eq!(link.resolve(&open, "obj_source").unwrap().id, "obj_dest");
        assert!(link.resolve(&open, "obj_gone").is_err());
        assert!(link.resolve(&scene(false, true), "obj_source").is_err());
        assert!(link.resolve(&scene(true, false), "obj_source").is_err());
        for id in ["obj_hidden", "obj_other_board"] {
            assert!(Target::Id(id.into()).resolve(&open, "obj_source").is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn navigate_back_key_restores_the_pre_jump_selection_and_camera() {
        use crate::viewer::{Availability, open};
        use gpui::{KeyDownEvent, Keystroke};

        gpui_platform::headless().run(|cx| {
            let window = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                open(crate::Launch {
                    source: crate::Source::Reply(Default::default()),
                    board: Some("brd_links".into()),
                    no_recent: true,
                }, window, cx)
            }).unwrap();
            window.update(cx, |viewer, window, cx| {
                viewer.availability = Availability::Live;
                viewer.scene = Some(Scene::from_snapshot(serde_json::from_str(&json!({
                    "board": "brd_links", "root": "/links", "revision": 1,
                    "objects": [
                        {"id": "obj_source", "type": "note", "rev": 1, "z": 0,
                         "frame": {"x": 0, "y": 0, "w": 100, "h": 100}, "props": {}},
                        {"id": "obj_far", "type": "note", "rev": 1, "z": 1,
                         "frame": {"x": 4000, "y": 0, "w": 4000, "h": 100}, "props": {}}
                    ]
                }).to_string()).unwrap()));
                viewer.selection.select("obj_source");
                viewer.camera.pan([30., 40.]);
                let previous = viewer.camera;
                viewer.open_note_link("obj_source", "easl:object/obj_far", window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_far"));
                assert_ne!(viewer.camera.zoom(), previous.zoom());
                assert_ne!(viewer.camera.offset, previous.offset);

                viewer.key_down(&KeyDownEvent {
                    keystroke: Keystroke::parse("ctrl-[").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                }, window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_source"));
                assert_eq!(viewer.camera.zoom(), previous.zoom());
                assert_eq!(viewer.camera.offset, previous.offset);
                assert!(!viewer.navigation.can_back());
            }).unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[test]
    fn visible_target_adds_no_stop_and_back_restores_each_view_changing_jump() {
        let mut history = History::default();
        let mut camera = Camera::default();
        let viewport = Frame { x: 0., y: 0., w: 400., h: 300. };
        let visible = Frame { x: 20., y: 20., w: 100., h: 100. };
        history.show(&mut camera, visible, viewport, None);
        assert!(!history.can_back());
        history.show(&mut camera, Frame { x: 2000., ..visible }, viewport, Some("obj_source"));
        let far = camera;
        assert_eq!(far.zoom(), 1.);
        let oversized = Frame { x: -5000., w: 1000., h: 900., ..visible };
        history.show(&mut camera, oversized, viewport, Some("obj_far"));
        let shown = camera.screen_frame(oversized);
        assert!(shown.w <= 360. && shown.h <= 260.);
        assert_eq!(history.back(&mut camera, [200., 150.]), Some(Some("obj_far".into())));
        assert_eq!(camera.offset, far.offset);
        assert_eq!(camera.zoom(), far.zoom());
        assert_eq!(history.back(&mut camera, [200., 150.]), Some(Some("obj_source".into())));
        assert_eq!(camera.offset, [0., 0.]);
        assert_eq!(history.back(&mut camera, [200., 150.]), None);
    }
}
