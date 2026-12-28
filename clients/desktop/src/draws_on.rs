//! Which machine draws a browser tile: what its menu lists, and how its page goes to another one. The page
//! goes on there at the address where it is, with the sign-ins of that machine.

use super::board_tabs::BoardKey;
use super::menu::Rows;
use super::{Availability, Viewer, editable, short_line};
use easl_desktop::{BoardObject, Drawer, ReviewChange, PageLook, TransportError};
use gpui::{Context, SharedString, Window};
use serde_json::json;
use smol::future;
use std::time::Duration;

/// How long the machine that draws a page has to say where the page is, before the page goes without its word.
pub(super) const ANSWERS: Duration = Duration::from_secs(5);
/// How long a move takes before it says so.
const PATIENCE: Duration = Duration::from_millis(400);
const MOVING: &str = "Moving the page…";

/// What of a page moving it loses, for good: a string that says whether another page waits for this one, its
/// form is filled in, or there is something in its fields, which may have been there from the start.
pub(super) const LEFT: &str = r#"(() => {
  if (window.opener && !window.opener.closed) return 'opener';
  const shown = (fields) => [...document.querySelectorAll(fields)].filter((field) => field.getClientRects().length);
  const fields = shown('input:not([type=range], [type=color]), textarea');
  const chosen = (field) => {
    if (field.multiple) return [...field.options].some((option) => option.selected !== option.defaultSelected);
    const first = [...field.options].findLast((option) => option.defaultSelected)
      ?? (field.size > 1 ? null : field.querySelector('option:not(:disabled)'));
    return (field.selectedOptions[0] ?? null) !== first;
  };
  if (fields.some((field) => field.value !== field.defaultValue || field.checked !== field.defaultChecked)
    || shown('select:enabled').some(chosen)) return 'changed';
  const at = document.activeElement;
  const holds = at && (at.tagName === 'IFRAME' || at.isContentEditable && at.textContent.trim())
    || fields.some((field) => field.value && !/^(checkbox|radio|submit|button|reset|image)$/.test(field.type));
  return holds ? 'holds' : '';
})()"#;

/// A machine that a page can be drawn on, or that draws it now and is away.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Machine {
    pub(super) id: String,
    /// Its name, by which the tile says where its page is.
    pub(super) host: String,
}

/// A tile that the user moves, as it was when they chose where.
struct Moved {
    on: Shown,
    was: BoardObject,
    to: Machine,
}

/// The board that the window shows, in its tab and since it was opened.
#[derive(PartialEq)]
struct Shown {
    tab: Option<BoardKey>,
    board: String,
    opening: Option<String>,
}

/// This app, as the tiles name it.
pub(super) struct Own {
    pub(super) machine: Machine,
    /// It has a browser and a name that lasts, and the board's host reaches it.
    pub(super) draws: bool,
}

/// What a tile's menu lists: the machines that can draw the page of `object`, each by its label and whether it
/// does now. `drawers` are the apps attached to the board, if the host tells, and `local` whether the board's
/// files are here: an app has a file only on the host's own machine.
pub(super) fn machines(object: &BoardObject, own: Option<&Own>, drawers: Option<&[Drawer]>, local: bool) -> Vec<(String, Machine, bool)> {
    let Some(page) = object.page.as_deref() else { return Vec::new() };
    let now = object.drawing_machine.as_deref();
    let file = is_file(&page.url);
    let mut listed = Vec::new();
    if let Some(own) = own.filter(|own| now == Some(&own.machine.id) || own.draws && (!file || local)) {
        listed.push(("This Computer".to_owned(), own.machine.clone(), now == Some(&own.machine.id)));
    }
    let known = drawers.unwrap_or_default();
    let mut others: Vec<_> = known.iter()
        .filter(|drawer| !file || now == Some(&drawer.identity))
        .map(|drawer| Machine { id: drawer.identity.clone(), host: drawer.host.clone() })
        .filter(|machine| own.is_none_or(|own| own.machine.id != machine.id))
        .collect();
    let away = now.filter(|now| !listed.iter().any(|(.., drawn)| *drawn) && !others.iter().any(|machine| machine.id == *now));
    others.extend(away.map(|id| Machine { id: id.to_owned(), host: page.drawer.clone().unwrap_or_default() }));
    others.sort_unstable_by(|a, b| (&a.host, &a.id).cmp(&(&b.host, &b.id)));
    others.dedup_by(|a, b| a.id == b.id);
    let labels: Vec<_> = others.iter().map(|machine| {
        let mut label = short_line(if machine.host.is_empty() { &machine.id } else { &machine.host });
        if others.iter().any(|other| other.id != machine.id && other.host == machine.host) {
            label += &format!(" · {}", &machine.id[machine.id.len().saturating_sub(6)..]);
        }
        if drawers.is_some() && away == Some(&machine.id) {
            label += " (offline)";
        }
        label
    }).collect();
    listed.extend(labels.into_iter().zip(others).map(|(label, machine)| {
        let drawn = now == Some(&machine.id);
        (label, machine, drawn)
    }));
    listed
}

fn is_file(url: &str) -> bool {
    url.get(..5).is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
}

/// The items of the menu of the tile `id` for its `machines`.
pub(super) fn rows(id: &str, machines: Vec<(String, Machine, bool)>) -> Rows {
    let mut rows = Rows::default();
    for (label, machine, drawn) in machines {
        let id = id.to_owned();
        rows.call(label, move |viewer, window, cx| viewer.draw_on(id.clone(), machine.clone(), window, cx)).check(drawn);
    }
    rows
}

/// What the user is asked before a page moves that would lose something, or may as far as `seen` tells. `typed`: they
/// typed into it here.
fn question(seen: &PageLook, typed: bool) -> Option<&'static str> {
    match (seen.opened, seen.left.as_deref()) {
        (Some(true), _) => Some("The sign-in in its other window will be lost."),
        (_, Some("opener")) => Some("The sign-in in this window will be lost."),
        (_, Some("changed")) => Some("What is filled in will be lost."),
        (_, Some("holds")) if typed => Some("What is filled in will be lost."),
        // An app or a host from before this one.
        (None, None) => Some("An open form or sign-in may be lost."),
        (None, _) => Some("A sign-in in another window may be lost."),
        _ => None,
    }
}

/// What the machine that draws a page said of it, or none where it did not answer: the page then goes on at the
/// last address that the board has. An error is a reason to leave the page where it is.
pub(super) fn heard(answer: Option<Result<PageLook, TransportError>>) -> Result<Option<PageLook>, SharedString> {
    match answer {
        Some(Ok(seen)) => Ok(Some(seen)),
        Some(Err(TransportError::Server { code, message })) if code != "unavailable" => {
            Err(format!("Not moved: {}", short_line(&message)).into())
        }
        Some(Err(_)) | None => Ok(None),
    }
}

impl Viewer {
    /// Has this app draw the page of the tile `id`.
    pub(super) fn draw_here(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(own) = self.browsers.own() {
            self.draw_on(id.to_owned(), own.machine, window, cx);
        }
    }

    /// Has the page of the tile `id` go on on `to`. Asks first where that loses what the user did in it.
    pub(super) fn draw_on(&mut self, id: String, to: Machine, window: &mut Window, cx: &mut Context<Self>) {
        let Some(object) = self.edit_scene().and_then(|scene| scene.object(&id)) else {
            self.edits.notice = Some("Board editing is unavailable.".into());
            return cx.notify();
        };
        if object.drawing_machine.as_deref() == Some(&to.id) {
            return;
        }
        let was = object.clone();
        let Some(on) = self.shown() else { return };
        let look = cx.background_executor().spawn(self.browsers.look(&was, on.opening.as_deref()));
        let moved = Moved { on, was, to };
        cx.spawn_in(window, async move |viewer, cx| {
            let slow = async {
                cx.background_executor().timer(PATIENCE).await;
                let _ = viewer.update(cx, |viewer, cx| {
                    viewer.edits.notice = Some(MOVING.into());
                    cx.notify();
                });
                future::pending().await
            };
            let mut seen = future::or(look, slow).await;
            let asked = viewer.update_in(cx, |viewer, window, cx| {
                viewer.end_moving(cx);
                viewer.still(&moved)?;
                let Some(detail) = seen.as_ref().ok().and_then(Option::as_ref)
                    .and_then(|seen| question(seen, viewer.browsers.typed_into(&moved.was.id)))
                else {
                    return Ok(None);
                };
                let here = viewer.browsers.own().is_some_and(|own| own.machine == moved.to);
                let place = if here { "this computer".into() } else { short_line(&moved.to.host) };
                Ok(Some(viewer.ask_first(format!("Move this page to {place}?"), detail, "Move", window, cx)))
            });
            let Ok(asked) = asked else { return };
            match asked {
                Ok(None) => {}
                Ok(Some(answer)) => {
                    if answer.recv().await.is_err() {
                        return;
                    }
                    // The page may have gone on while the question was there.
                    let look = viewer.update(cx, |viewer, _| {
                        viewer.still(&moved).map(|tile| viewer.browsers.look(tile, moved.on.opening.as_deref()))
                    });
                    let Ok(look) = look else { return };
                    seen = match look {
                        Ok(look) => cx.background_executor().spawn(look).await,
                        Err(notice) => Err(notice),
                    };
                }
                Err(notice) => seen = Err(notice),
            }
            let _ = viewer.update(cx, |viewer, cx| {
                if let Err(notice) = seen.and_then(|seen| viewer.move_page(&moved, seen)) {
                    viewer.edits.notice = Some(notice);
                }
                cx.notify();
            });
        }).detach();
    }

    fn end_moving(&mut self, cx: &mut Context<Self>) {
        if self.edits.notice.as_deref() == Some(MOVING) {
            self.edits.notice = None;
            cx.notify();
        }
    }

    fn shown(&self) -> Option<Shown> {
        let scene = self.scene.as_ref()?;
        Some(Shown { tab: self.board_tabs.active_key().cloned(), board: scene.board.clone(), opening: scene.opening.clone() })
    }

    /// The tile as it is now, if the user can still move it as they chose to.
    fn still(&self, Moved { on, was, to }: &Moved) -> Result<&BoardObject, SharedString> {
        // Whatever the user has opened over the board by now.
        let Some(scene) = editable(&self.availability, &self.scene) else { return Err("Not moved: the board is not connected.".into()) };
        if self.shown().as_ref() != Some(on) {
            return Err("Not moved: the board changed meanwhile.".into());
        }
        let Some(object) = scene.object(&was.id).filter(|object| object.page.is_some()) else {
            return Err("Not moved: the tile is gone.".into());
        };
        // Someone moved it, or sent it elsewhere.
        if !object.same_page(was) {
            return Err("Not moved: the page changed meanwhile.".into());
        }
        if !self.browsers.reaches(&to.id) {
            return Err(format!("Not moved: {} is offline.", short_line(&to.host)).into());
        }
        Ok(object)
    }

    /// Writes where the page goes on, if it is still the one that the user moved. `seen` is where it is.
    fn move_page(&mut self, moved: &Moved, seen: Option<PageLook>) -> Result<(), SharedString> {
        let object = self.still(moved)?.clone();
        let to = &moved.to;
        let saved = || object.page.as_ref().map(|page| page.url.clone()).unwrap_or_default();
        let url = seen.and_then(|seen| seen.url).filter(|url| !url.is_empty()).unwrap_or_else(saved);
        if is_file(&url) && !(self.connection.local() && self.browsers.own().is_some_and(|own| own.machine.id == to.id)) {
            return Err(format!("Not moved: {} does not have the file.", short_line(&to.host)).into());
        }
        self.edits.queue_draws(&object, ReviewChange::Draws { machine: json!({"id": to.id, "host": to.host}), url });
        self.browsers.forget_trouble(&moved.was.id);
        self.drain_edits();
        Ok(())
    }

    /// Whether this app can take over the page of `object`: it would keep the tile of another machine's file and
    /// never have the file.
    pub(super) fn can_draw_here(&self, object: &BoardObject) -> bool {
        matches!(self.availability, Availability::Live)
            && self.browsers.own().is_some_and(|own| own.draws && object.drawing_machine.as_deref() != Some(&own.machine.id))
            && (self.connection.local() || !object.page.as_deref().is_some_and(|page| is_file(&page.url)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(machine: Option<(&str, &str)>, url: &str) -> BoardObject {
        let mut props = json!({"url": url});
        if let Some((id, host)) = machine {
            props["drawingMachine"] = json!({"id": id, "host": host});
        }
        serde_json::from_str(&json!({
            "id": "obj_page", "type": "browser", "rev": 1, "z": 0, "frame": {"x": 0, "y": 0, "w": 300, "h": 200}, "props": props,
        }).to_string()).unwrap()
    }

    fn drawer(identity: &str, client: &str, host: &str) -> Drawer {
        Drawer { identity: identity.into(), client: client.into(), host: host.into() }
    }

    fn own(draws: bool) -> Own {
        Own { machine: Machine { id: "mch_here".into(), host: "desk".into() }, draws }
    }

    #[test]
    fn the_menu_lists_each_machine_that_can_draw_and_checks_the_one_that_does() {
        let attached = [
            drawer("mch_studio", "cli_a", "studio"), drawer("mch_studio", "cli_b", "studio"),
            drawer("mch_here", "cli_c", "desk"), drawer("mch_laptop", "cli_d", "laptop"),
        ];
        let listed = |machine, url: &str, own: Option<&Own>, attached: Option<&[Drawer]>, local| {
            rows("obj_page", machines(&page(machine, url), own, attached, local)).items()
                .map(|item| format!("{}{}", if item.mark.is_some() { "✓ " } else { "" }, item.label)).collect::<Vec<_>>()
        };
        const WEB: &str = "https://example.com/";
        let studio = Some(("mch_studio", "studio"));
        let away = Some(("mch_attic", "attic"));
        assert_eq!(listed(studio, WEB, Some(&own(true)), Some(&attached), false), ["This Computer", "laptop", "✓ studio"]);
        assert_eq!(listed(Some(("mch_here", "desk")), WEB, Some(&own(true)), Some(&attached), false), ["✓ This Computer", "laptop", "studio"]);
        assert_eq!(listed(away, WEB, Some(&own(true)), Some(&attached), false), ["This Computer", "✓ attic (offline)", "laptop", "studio"]);
        assert_eq!(listed(studio, WEB, Some(&own(false)), Some(&attached), false), ["laptop", "✓ studio"], "without a browser this one draws nothing");
        assert_eq!(listed(None, WEB, Some(&own(true)), Some(&attached), false), ["This Computer", "laptop", "studio"]);
        // A host that does not tell who is attached.
        assert_eq!(listed(studio, WEB, Some(&own(true)), None, false), ["This Computer", "✓ studio"]);
        // Two apps on machines of one name.
        let twins = [drawer("mch_first1", "cli_a", "studio"), drawer("mch_other2", "cli_b", "studio")];
        assert_eq!(listed(None, WEB, None, Some(&twins), false), ["studio · first1", "studio · other2"]);
        // No other machine has the file.
        assert_eq!(listed(studio, "file:///a.html", Some(&own(true)), Some(&attached), false), ["✓ studio"]);
        assert_eq!(listed(studio, "FILE:///a.html", Some(&own(true)), Some(&attached), false), ["✓ studio"]);
        assert_eq!(listed(studio, "file:///a.html", Some(&own(true)), Some(&attached), true), ["This Computer", "✓ studio"]);
    }

    #[test]
    fn a_move_asks_only_where_it_loses_something() {
        let asks = |left: &str, opened, typed| {
            question(&PageLook { url: None, left: Some(left.into()), opened: Some(opened) }, typed).is_some()
        };
        assert!(!asks("", false, false) && !asks("", false, true), "a page with nothing in it");
        assert!(asks("changed", false, false) && asks("opener", false, false) && asks("", true, false));
        assert!(asks("holds", false, true) && !asks("holds", false, false), "a field that the page came with was taken for the user's");
        let tells = |left: Option<&str>| question(&PageLook { url: None, left: left.map(str::to_owned), opened: None }, false).unwrap();
        assert_eq!(tells(Some("changed")), "What is filled in will be lost.");
        assert!([Some(""), None].iter().all(|left| tells(*left).contains("may be lost")), "what nobody knows was taken for none");
    }

    #[test]
    fn a_machine_that_is_away_or_silent_leaves_the_saved_address_and_a_refusal_leaves_the_page() {
        let server = |code: &str| Some(Err(TransportError::Server { code: code.into(), message: "no".into() }));
        for answer in [None, server("unavailable"), Some(Err(TransportError::Unconfirmed))] {
            assert!(heard(answer).unwrap().is_none());
        }
        assert_eq!(heard(server("not_found")).err().unwrap(), "Not moved: no");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_page_goes_on_where_it_is_unless_its_tile_its_board_or_the_machine_changed_meanwhile() {
        use super::super::browser_tiles::tests::with_page;
        use easl_desktop::{EditAction, EditOutcome, Scene};

        with_page(|cx, handle, _events| {
            handle.update(cx, |viewer, window, _| {
                let studio = Machine { id: "mch_studio".into(), host: "studio".into() };
                let scene = |props: serde_json::Value| Scene::from_snapshot(serde_json::from_str(&json!({
                    "board": "brd_page", "root": "/board", "revision": 1, "opening": "opn_1",
                    "objects": [{"id": "obj_page", "type": "browser", "rev": 7, "z": 0,
                        "frame": {"x": 0, "y": 0, "w": 300, "h": 200}, "props": props}],
                }).to_string()).unwrap());
                let show = |viewer: &mut Viewer, props| {
                    viewer.scene = Some(scene(props));
                    viewer.scene.as_ref().unwrap().object("obj_page").unwrap().clone()
                };
                let on = |machine: &str, url: &str| json!({"url": url, "drawingMachine": {"id": machine, "host": machine}});
                let seen = |url: Option<&str>| Some(PageLook { url: url.map(str::to_owned), ..PageLook::default() });
                viewer.browsers.drawers(vec![drawer("mch_studio", "cli_a", "studio")], window);

                let was = show(viewer, on("mch_attic", "https://example.com/saved"));
                let moves = |on: Shown, viewer: &mut Viewer, to: &Machine, url: Option<&str>| {
                    viewer.move_page(&Moved { on, was: was.clone(), to: to.clone() }, seen(url))
                };
                let here = |viewer: &Viewer| viewer.shown().unwrap();
                for (now, goes) in [(Some("https://example.com/now"), "https://example.com/now"), (None, "https://example.com/saved"), (Some(""), "https://example.com/saved")] {
                    viewer.edits = Default::default();
                    let scene = scene(on("mch_attic", "https://example.com/saved"));
                    let _ = viewer.edits.author(scene.epoch, EditAction::Delete { id: "obj_other".into() });
                    moves(here(viewer), viewer, &studio, now).unwrap();
                    viewer.edits.finish(Ok(EditOutcome::Updated));
                    let sent = viewer.edits.next_queued_edit(&scene).unwrap();
                    let EditAction::Review { rev: 7, change: ReviewChange::Draws { machine, url }, .. } = sent.action else {
                        panic!("not one write of both");
                    };
                    assert_eq!((machine, &*url), (json!({"id": "mch_studio", "host": "studio"}), goes));
                }

                viewer.edits = Default::default();
                let gone = Machine { id: "mch_gone".into(), host: "attic".into() };
                assert_eq!(moves(here(viewer), viewer, &gone, None).unwrap_err(), "Not moved: attic is offline.");
                let tab = Some(BoardKey::new(easl_desktop::Link::Socket("/other".into()), "brd_page".into()));
                for elsewhere in [
                    Shown { board: "brd_other".into(), ..here(viewer) }, Shown { opening: Some("opn_0".into()), ..here(viewer) },
                    Shown { tab, ..here(viewer) },
                ] {
                    assert_eq!(moves(elsewhere, viewer, &studio, None).unwrap_err(), "Not moved: the board changed meanwhile.");
                }
                assert_eq!(moves(here(viewer), viewer, &studio, Some("File:///etc/hosts")).unwrap_err(), "Not moved: studio does not have the file.");
                show(viewer, on("mch_laptop", "https://example.com/saved"));
                assert_eq!(moves(here(viewer), viewer, &studio, None).unwrap_err(), "Not moved: the page changed meanwhile.");
                let mut sent = on("mch_attic", "https://example.com/asked");
                sent["urlIntent"] = json!({"url": "https://example.com/asked", "rev": 8, "actor": {"kind": "user"}});
                show(viewer, sent);
                assert_eq!(moves(here(viewer), viewer, &studio, None).unwrap_err(), "Not moved: the page changed meanwhile.");
                viewer.scene.as_mut().unwrap().objects.clear();
                assert_eq!(moves(here(viewer), viewer, &studio, None).unwrap_err(), "Not moved: the tile is gone.");
                assert!(!viewer.edits.busy(), "a refused move was written");
            }).unwrap();
        });
    }
}
