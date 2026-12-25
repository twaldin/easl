//! Edit Here: the row's file in the user's own editor, at that line, in a new terminal beside the
//! tile. It runs where the board is, so a board of another host opens that host's file.

use super::content_links::{live_code_path, resolved};
use super::file_open::{GAP, clear_spot, taken};
use super::{Viewer, code_tiles::Layout};
use easl_desktop::{BoardObject, EditAction, Frame, Kind};
use gpui::{Context, Window};

/// Run by `sh` with the line and the path. The host's login shell reads no interactive settings,
/// where many people name their editor, so an unset one is asked for there. The marker skips what
/// those settings print.
const SCRIPT: &str = r#"line=$1 path=$2
editor=${VISUAL:-$EDITOR}
if [ -z "$editor" ]; then
  editor=$("${SHELL:-sh}" -lic 'echo easl-editor; printenv VISUAL || printenv EDITOR' </dev/null 2>/dev/null | sed -n '/easl-editor$/{n;p;q;}')
fi
if [ -z "$editor" ]; then
  if command -v nvim >/dev/null; then editor=nvim; else editor=vi; fi
fi
eval "set -- $editor"
case ${1##*/} in
  vi|vim|nvim|view|nano|pico|emacs|emacsclient|micro|kak|hx|helix|joe|mg|ne) set -- "$@" "+$line" "$path" ;;
  code|codium|cursor) set -- "$@" --goto "$path:$line" ;;
  *) set -- "$@" "$path" ;;
esac
exec "$@""#;

fn command(path: &str, line: usize) -> Vec<String> {
    ["sh", "-c", SCRIPT, "easl-edit", &line.to_string(), path].map(str::to_owned).into()
}

#[derive(Debug, PartialEq)]
pub(super) struct EditTarget {
    tile: String,
    path: String,
    line: usize,
}

impl Viewer {
    /// What Edit Here opens for `object`: the row under `at`, or the one a command means when no
    /// pointer aims it.
    pub(super) fn edit_target(&self, object: &BoardObject, at: Option<[f64; 2]>) -> Option<EditTarget> {
        let scene = self.scene.as_ref()?;
        let layout = Layout::new(object, self.camera.screen_frame(object.frame), self.camera.zoom());
        let (path, line) = match object.kind {
            Kind::Code => {
                let path = live_code_path(object, &scene.root)?;
                let row = at.zip(layout).and_then(|(at, layout)| Some(self.code.row_at(&object.id, layout, at)?.0));
                (path, row.or_else(|| Some(self.code_aim(object)?.line)).unwrap_or(1))
            }
            Kind::Changes => {
                let (row, window) = self.changes.row_at(&object.id, layout?, at?)?;
                let nav = window.changes.as_ref()?;
                let (path, line) = nav.target(row - window.start)?;
                (resolved(path, nav.worktree()).into_owned(), line?)
            }
            _ => return None,
        };
        Some(EditTarget { tile: object.id.clone(), path, line })
    }

    /// The Edit Here command, on the selected code tile.
    pub(super) fn edit_selected_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.scene.as_ref().zip(self.selection.single())
            .and_then(|(scene, id)| self.edit_target(scene.object(id)?, None));
        match target {
            Some(target) => self.edit_here(target, window, cx),
            None => {
                self.edits.notice = Some("Select a code tile first.".into());
                cx.notify();
            }
        }
    }

    pub(super) fn edit_here(&mut self, target: EditTarget, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let Some(scene) = self.edit_scene().filter(|scene| !scene.closed) else {
            self.edits.notice = Some("Board editing is unavailable.".into());
            return;
        };
        if self.edits.busy() {
            self.edits.notice = Some("Another edit is still saving.".into());
            return;
        }
        let Some(tile) = scene.object(&target.tile) else { return };
        let from = tile.frame;
        let beside = Frame { x: from.x + from.w + GAP, y: from.y, w: 720., h: from.h.clamp(400., 800.) };
        let edit = EditAction::RunTerminal {
            frame: clear_spot(beside, &taken(scene)),
            title: target.path.rsplit('/').next().unwrap_or_default().to_owned(),
            command: command(&target.path, target.line),
            cwd: tile.file_root.as_deref().filter(|root| !root.is_empty())
                .map(|root| resolved(root, &scene.root).into_owned()),
        };
        let epoch = scene.epoch;
        self.leave_tile(window, cx);
        let edit = self.edits.author(epoch, edit);
        self.send_edit(edit);
    }

    /// The host made the terminal: it comes whole into view with the keys, unless the user went on
    /// to something else that takes them.
    pub(super) fn editor_opened(&mut self, id: &str, window: &Window) {
        let Some(frame) = self.scene.as_ref().and_then(|scene| scene.object(id)?.drawable_frame()) else { return };
        let free = !self.navigation_takes_text() && self.terminals.typing().is_none() && self.browser_typing(window).is_none();
        self.show_link_target_in(id, frame, self.navigation_viewport(window));
        if free {
            self.terminals.focus(id.to_owned());
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Runs the script with a login shell that prints a banner and knows `settings`, and with
    /// editors that print the arguments they got.
    fn edited(environment: &[(&str, &str)], settings: &str, path: &str) -> String {
        use std::{fs, os::unix::fs::PermissionsExt, process::Command};

        let dir = tempfile::tempdir().unwrap();
        let program = |name: &str, body: &str| {
            let file = dir.path().join(name);
            fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
            file
        };
        for name in ["nvim", "nano", "code", "my edit"] {
            program(name, &format!("printf '%s' '{name}'; printf '|%s' \"$@\""));
        }
        let shell = program("login", &format!("echo Welcome; {settings} exec /bin/sh -c \"$2\""));
        let argv = command(path, 42);
        let out = Command::new("/bin/sh").args(&argv[1..])
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .env("SHELL", shell)
            .envs(environment.iter().copied())
            .output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn edit_here_opens_the_users_editor_at_the_line_whatever_the_path_holds() {
        let path = "/src/it's a \"$HOME\" `x`; *.rs";
        assert_eq!(edited(&[("VISUAL", "nano -w"), ("EDITOR", "code")], "", path), format!("nano|-w|+42|{path}"));
        assert_eq!(edited(&[("EDITOR", "'my edit' --new")], "", path), format!("my edit|--new|{path}"));
        assert_eq!(edited(&[("VISUAL", "code --wait")], "", path), format!("code|--wait|--goto|{path}:42"));
        // Set only in the login shell's own settings.
        assert_eq!(edited(&[], "export EDITOR=nano;", path), format!("nano|+42|{path}"));
        // Set nowhere: that shell's banner is not an editor.
        assert_eq!(edited(&[], "", path), format!("nvim|+42|{path}"));
    }
}
