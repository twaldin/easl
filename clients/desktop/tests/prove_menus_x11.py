#!/usr/bin/env python3
"""Prove the menus, Edit Here, content zoom, pictures and image reloads against private X11 and easld."""

import argparse
from contextlib import ExitStack
import io
import json
import os
from pathlib import Path
import shlex
import signal
import sys

sys.dont_write_bytecode = True

from PIL import Image

from prove_m10_x11 import text_lines
from prove_m12_x11 import Replay
from prove_m14_x11 import FAKE_SSH, TARGET
from prove_x11 import (config_dir, Window, identical, interrupts, isolate, match, menu_bounds, owned_terminal_board, record,
                       require, software_display, until)

SOURCE = "".join(f"let row_{n} = {n};\n" for n in range(1, 61))
NOTE = "# Plan\n\n- [x] First\n- [ ] Second\n"
RED, BLUE = (200, 40, 40), (40, 60, 200)
# What each kind of selection must offer, and what it must not.
MENUS = {
    "canvas": (("New Terminal Here", "New Note Here", "Paste", "Select All", "Zoom to Fit"), ("Delete", "Duplicate")),
    "code": (("Edit Here", "Go to Definition", "Duplicate", "Arrange", "Content Zoom", "Copy as Image", "Delete"), ("Color", "Align")),
    "terminal": (("Paste", "Follow Files", "Mention", "Content Zoom", "Delete"), ("Duplicate", "Color")),
    "note": (("Edit", "Copy as Markdown", "Save as Markdown", "Duplicate"), ("Align", "Fill")),
    "shape": (("Edit Text", "Color", "Fill", "Arrange"), ("Content Zoom", "Align")),
    "group": (("Enter Group", "Rename", "Ungroup"), ("Content Zoom", "Edit Here")),
    "several": (("Arrange", "Content Zoom", "Copy Object IDs", "Delete"), ("Edit Here", "Enter Group")),
}
# From a menu's edge to where its labels start, after their icons.
LABELS = 36


class Menus(Replay):
    def right(self, point, *, shift=False):
        win = self.window
        self.move(point)
        self.quiet()
        x, y = point
        self.under = (x + 1, y + 1, x + 40, y + 20), win.capture().crop((x + 1, y + 1, x + 40, y + 20))
        if shift:
            win.xdo("keydown", "--window", win.id, "shift", "click", 3, "keyup", "--window", win.id, "shift")
        else:
            win.xdo("click", 3)

    def panel(self, image, at):
        """The menu whose first or last corner is at the pointer, from its right border inward."""
        x, y = at
        for dx, dy in ((1, 1), (-1, 1), (1, -1), (-1, -1)):
            corner = (x + dx * 6, y + dy * 5)
            if not (0 <= corner[0] < image.width and 0 <= corner[1] < image.height):
                continue
            ends = []
            for step in ((1, 0), (0, 1)):
                sign = dx if step[0] else dy
                px, py = corner
                while (0 <= px < image.width and 0 <= py < image.height
                       and any(match(image.getpixel((px, py)), name) for name in ("floating", "focus", "edge"))):
                    px, py = px + step[0] * sign, py + step[1] * sign
                ends.append(px if step[0] else py)
            left, right = sorted((x, ends[0]))
            top, bottom = sorted((y, ends[1]))
            if right - left > 120 and bottom - top > 40:
                return left, top, right, bottom
        raise AssertionError(f"no menu at {at}")

    def context(self, kind, at, label):
        """The menu at `at` holds what `kind` needs, all of it inside the window."""
        wanted, refused = MENUS[kind]

        def check(image):
            left, top, right, bottom = self.panel(image, at)
            require(left >= 0 and top >= 0 and right <= image.width and bottom <= image.height, "the menu leaves the window")
            rows = [text for text, _ in text_lines(image, (left + LABELS, top + 4, right - 2, bottom - 2))]
            for name in wanted:
                require(any(name in row for row in rows), f"{kind}: {name!r} is missing from {rows}")
            for name in refused:
                require(not any(row.startswith(name) for row in rows), f"{kind}: {name!r} cannot apply, but shows in {rows}")
            return dict(menu=kind, bounds=(left, top, right, bottom), items=rows)

        self.shot(label, check)
        return self.receipt["frames"][label]

    def closed(self):
        """What was under the pointer before the last right press shows again."""
        box, before = self.under
        self.wait("the menu closed", lambda: require(identical(before, self.window.capture().crop(box)), "a menu is open"))

    def bar(self, label, at, wanted):
        """The menu over the slim bottom bar from its button at `at`, all of it inside the window. Returns its rows, each with
        where it is."""
        win = self.window

        def check(image):
            left, top, right, bottom = bounds = menu_bounds(image, at, win.canvas_height - 8)
            require(left >= 0 and top >= 0 and right <= image.width and bottom <= win.canvas_height, "the menu leaves the board")
            rows = dict(text_lines(image, (left + 10, top + 4, right - 2, bottom - 2)))
            for name in wanted:
                require(any(name in row for row in rows), f"{label}: {name!r} is missing from {list(rows)}")
            return dict(bounds=bounds, rows=rows)

        self.shot(label, check)
        return self.receipt["frames"][label]["rows"]

    def props(self, id):
        return self.objects()[id]["props"]

    def picture(self, name):
        def check():
            got = self.box.run("xclip", "-o", "-selection", "clipboard", "-t", "image/png", env=self.window.env, check=False).stdout
            require(got.startswith(b"\x89PNG"), "the clipboard has no PNG")
            return got
        data = self.wait(f"{name} on the clipboard", check)
        (self.box.out / f"{name}.png").write_bytes(data)
        return Image.open(io.BytesIO(data)).convert("RGBA")


def unmarked(picture):
    """Neither marker of the viewer, nor the ring of a selection, is in a picture."""
    colors = {rgb for _, rgb in picture.convert("RGB").getcolors(1 << 24)}
    for color in ((255, 0, 255), (0, 255, 0)):
        require(color not in colors, f"a marker {color} is in the picture")
    require(sum(match(rgb, "selected") for rgb in picture.convert("RGB").crop((0, 0, picture.width, 2)).getdata()) < 20,
            "the selection's ring is in the picture")


def journey(box, viewer, easld, receipt, save, *, zmx):
    for key in ("PATH", "LD_LIBRARY_PATH", "TESSDATA_PREFIX", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    # The host starts terminals with its own environment: the editor of Edit Here is this one.
    editor, edited = box.home / "note args", box.home / "edited"
    editor.write_text(f"#!/bin/sh\nprintf '%s\\n' \"$@\" > '{edited}'\nexec cat\n")
    editor.chmod(0o755)
    box.env["VISUAL"] = f"'{editor}' --wait"
    os.environ.clear()
    os.environ.update(box.env)
    config, bindir, home = box.home / "desktop-config", box.home / ".local/bin", box.home / "user"
    config_dir(config)
    bindir.mkdir(parents=True)
    (home / "Downloads").mkdir(parents=True)
    (bindir / "zmx").symlink_to(zmx)
    (box.cwd / "a file's.rs").write_text(SOURCE)
    Image.new("RGB", (320, 200), RED).save(box.cwd / "shot.png")
    clicks = box.home / "clicks"
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, board, namespace, _ = host
        # The fixture's shell runs no command of its own; tiles here have one.
        (box.home / "proof-shell").write_text("#!/bin/sh\nexec bash --norc --noprofile \"$@\"\n")
        display, env = software_display(box, stack, screen=(1280, 880))
        env = dict(env, PATH=f"{bindir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace), HOME=str(home),
                   EASL_DESKTOP_CONFIG_DIR=str(config))
        # No desktop portal: a save goes to Downloads, and nothing leaves the private display.
        env.pop("DBUS_SESSION_BUS_ADDRESS", None)
        proof = Menus(box, endpoint, board, None, receipt, save)
        code = proof.create("code", (0, 0, 380, 300), path="a file's.rs")
        note = proof.create("note", (420, 0, 280, 200), title="Plan", markdown=NOTE)
        shape = proof.call("object.create", type="shape", overlap="allow", frame=dict(x=420, y=240, w=160, h=80),
                           props=dict(kind="rect", text="Queue"))["object"]["id"]
        image = proof.create("image", (740, 0, 260, 200), path="shot.png")
        mouse = proof.create("terminal", (0, 340, 380, 180), title="Mouse", command=[
            "bash", "--norc", "-c", f"printf '\\033[?1000h\\033[?1006hREADY'; stty raw -echo; exec cat > '{clicks}'"])
        inner = proof.create("note", (640, 400, 200, 100), title="Inner", markdown="One")
        group = proof.create("group", (620, 340, 240, 180), title="Set", members=[inner])
        with box.child("menus", viewer, "--socket", endpoint, "--board", board, "--no-recent", env=env) as (proc, proof.log):
            proof.window = Window(box, display, proc)
            proof.resize_for_drawing()
            until("live board ready", proc, lambda: require("board.get loaded " in proof.log.read_text(), "board not loaded"))
            footer = proof.window.capture()
            while match(footer.getpixel((4, proof.window.canvas_height - 1)), "background"):
                proof.window.canvas_height += 1
            canvas_height = proof.window.canvas_height
            proof.home()

            def inside(id, dx, dy):
                x, y, _, _ = proof.rect(id)
                return round(x + dx), round(y + dy)

            x, y, w, h = proof.rect(image)
            middle = (x + w // 2, y + h // 2)
            proof.wait("the image shows", lambda: require(
                max(abs(a - b) for a, b in zip(proof.window.capture().getpixel(middle), RED)) < 12, "no red picture"))

            # Each menu, by the mouse, on something that was not selected.
            empty = inside(shape, 40, 110)
            spots = dict(canvas=empty, code=inside(code, 120, 110), note=inside(note, 60, 90), shape=inside(shape, 80, 40),
                         group=inside(group, 60, 14))
            for at, (kind, point) in enumerate(spots.items(), 1):
                proof.right(point)
                proof.context(kind, point, f"{at:02}-{kind}")
                proof.press("Escape")
                proof.closed()

            # A program that asked for the mouse gets the right button; with Shift the viewer does.
            point = inside(mouse, 120, 60)
            tx, ty, tw, th = proof.rect(mouse)
            proof.wait("the program reads the mouse", lambda: require(clicks.exists(), "not started"))
            proof.quiet()
            proof.right(point)
            proof.wait("the program got the right button", lambda: require(b"\x1b[<2;" in clicks.read_bytes(), "no report"))
            proof.closed()
            seen = clicks.read_bytes()
            proof.right(point, shift=True)
            proof.context("terminal", point, "06-terminal")
            proof.press("Escape")
            proof.closed()
            require(clicks.read_bytes() == seen, "the program also got the press that opened the menu")
            proof.press("ctrl+Escape")

            # New Terminal Here puts its corner where the menu was opened, or as close to there as there is room.
            before = proof.objects().keys()
            proof.right(empty)
            proof.context("canvas", empty, "07-canvas-again")
            proof.type("new t")
            proof.press("Return")

            def created():
                new = proof.objects().keys() - before
                require(len(new) == 1, f"one new terminal expected: {new}")
                return next(iter(new))

            made = proof.wait("New Terminal Here", created)
            frame, wanted = proof.objects()[made]["frame"], proof.world(empty)
            others = [proof.objects()[id]["frame"] for id in before]

            def meets(y):
                return any(frame["x"] < o["x"] + o["w"] and o["x"] < frame["x"] + frame["w"] and
                           y < o["y"] + o["h"] and o["y"] < y + frame["h"] for o in others)

            require(abs(frame["x"] - wanted[0]) < 3 and frame["y"] > wanted[1] - 3 and not meets(frame["y"]) and
                    (frame["y"] < wanted[1] + 3 or meets(wanted[1])), f"{frame} is not as close to {wanted} as there is room")
            # The new terminal takes the keys once it runs.
            proof.quiet()
            proof.press("ctrl+Escape", "ctrl+z")
            proof.wait("undo removes it", lambda: require(made not in proof.objects(), "still there"))
            # The viewer logs a board before it shows it, and Home fits what it shows.
            proof.quiet()
            proof.home()

            # Edit Here, on the row under the pointer, with the host's own editor.
            proof.right(spots["code"])
            info = proof.context("code", spots["code"], "08-code-again")
            before = proof.objects().keys()
            proof.type("edit")
            proof.press("Return")
            made = proof.wait("Edit Here makes a terminal", created)
            proof.wait("the editor runs", lambda: require(edited.exists() and len(edited.read_text().splitlines()) == 2, "no editor"))
            require(edited.read_text().splitlines() == ["--wait", str(box.cwd / "a file's.rs")], edited.read_text())
            line = int(proof.props(made)["command"][-2])
            require(3 <= line <= 9, f"Edit Here opened line {line}")
            proof.press("ctrl+Escape")
            proof.call("object.delete", id=made)
            proof.wait("the editor's tile is gone", lambda: require(made not in proof.objects(), "still there"))
            proof.quiet()
            proof.home()

            # Content zoom, from the submenu by the keyboard; undo goes back.
            proof.click_tile(note, header=True)
            proof.press("Menu")
            proof.type("con")
            proof.press("Right")
            proof.type("15")
            proof.press("Return")
            proof.wait("the note is at 150%", lambda: require(proof.props(note).get("zoom") == 1.5, proof.props(note)))
            proof.press("ctrl+super+minus")
            proof.wait("one step out", lambda: require(proof.props(note).get("zoom") == 1.25, proof.props(note)))
            proof.press("ctrl+z", "ctrl+z")
            proof.wait("undo restores 100%", lambda: require(proof.props(note).get("zoom", 1) == 1, proof.props(note)))

            # A color from a submenu, by the mouse.
            proof.right(spots["shape"])
            info = proof.context("shape", spots["shape"], "09-shape-again")
            left, top, right, bottom = info["bounds"]
            rows = dict(text_lines(proof.window.capture(), (left + LABELS, top + 4, right - 2, bottom - 2)))
            row = next(box for text, box in rows.items() if text.startswith("Color"))
            proof.move((left + 30, round((row[1] + row[3]) / 2)))

            def swatches(image):
                hits = [box for text, box in text_lines(image, (right + 1, top, min(right + 200, image.width), image.height))
                        if "Violet" in text]
                require(len(hits) == 1, "the submenu does not show its colors")
                return dict(violet=hits[0])

            proof.shot("10-colors", swatches)
            violet = receipt["frames"]["10-colors"]["violet"]
            proof.click(round((violet[0] + violet[2]) / 2), round((violet[1] + violet[3]) / 2))
            proof.wait("the shape is violet", lambda: require(proof.props(shape).get("color") == "violet", proof.props(shape)))

            # Pictures: the whole tile at twice its size, without its ring, on the clipboard and in a file.
            proof.click_tile(code, header=True)
            proof.press("ctrl+shift+c")
            shot = proof.picture("11-picture-code")
            require(shot.size == (760, 600), f"the picture of a 380 by 300 tile is {shot.size}")
            require(shot.getpixel((0, 0))[3] < 40 and shot.getpixel((380, 300))[3] == 255, "the round corners are not clear")
            unmarked(shot)
            words = " ".join(text for text, _ in text_lines(shot.convert("RGB"), (0, 52, 760, 600)))
            require("row" in words, f"no code in the picture: {words}")
            proof.press("ctrl+shift+e")
            saved = home / "Downloads" / "a file's.rs.png"
            proof.wait("Save as PNG", lambda: require(saved.exists() and saved.stat().st_size > 1000, "no file"))
            with Image.open(saved) as image_file:
                require(image_file.size == shot.size, "the saved picture has another size")
            proof.press("ctrl+shift+e")
            proof.wait("a second save keeps the first", lambda: require(
                (home / "Downloads" / "a file's.rs 2.png").exists(), "no second file"))

            proof.right(spots["note"])
            proof.context("note", spots["note"], "12-note-again")
            proof.type("save as m")
            proof.press("Return")
            proof.wait("Save as Markdown", lambda: require((home / "Downloads" / "Plan.md").read_text() == NOTE
                                                           if (home / "Downloads" / "Plan.md").exists() else False, "no file"))

            # An image saved again shows without a touch.
            Image.new("RGB", (320, 200), BLUE).save(box.cwd / "shot.png")
            proof.wait("the new picture shows", lambda: require(
                max(abs(a - b) for a, b in zip(proof.window.capture().getpixel(middle), BLUE)) < 12, "still the old picture"))

            # Several tiles; the menu near the window's corner stays inside.
            proof.press("ctrl+a")
            corner = inside(mouse, 330, 150)
            proof.right(corner, shift=True)
            proof.context("several", corner, "13-several")
            proof.press("Escape")
            proof.closed()
            proof.evidence("menus", kinds=list(MENUS), mouse_mode=True, placed_here=True, edit_here_line=line, zoom_undone=True,
                           picture=shot.size, saved_twice=True, image_reloaded=True)
            proof.window.quit()

        # The same board over SSH: the file and the editor are on the far side.
        remote, calls, ssh_bin = box.scratch / "remote", box.scratch / "ssh-calls", box.scratch / "ssh-bin"
        (remote / ".local/state/easl").mkdir(parents=True)
        (remote / ".local/state/easl/easl.sock").symlink_to(endpoint)
        ssh_bin.mkdir()
        (ssh_bin / "ssh").write_text(FAKE_SSH.format(calls=shlex.quote(str(calls)), home=shlex.quote(str(remote))))
        (ssh_bin / "ssh").chmod(0o700)
        env["PATH"] = f"{ssh_bin}{os.pathsep}{env['PATH']}"
        edited.unlink()
        settings = config / "settings.json"
        settings.write_text(json.dumps(json.loads(settings.read_text()) | dict(footer="slim")))
        with box.child("menus-ssh", viewer, "--ssh", TARGET, "--board", board, "--no-recent", env=env) as (proc, proof.log):
            win = proof.window = Window(box, display, proc)
            proof.resize_for_drawing()
            win.canvas_height = win.height - 32
            until("the board over SSH", proc, lambda: require("board.get loaded " in proof.log.read_text(), "board not loaded"))
            proof.home()

            def shows(color):
                x, y, w, h = proof.rect(image)
                pixel = proof.window.capture().getpixel((x + w // 2, y + h // 2))
                require(max(abs(a - b) for a, b in zip(pixel, color)) < 12, f"{pixel} is not {color}")

            proof.wait("the image over SSH", lambda: shows(BLUE))
            proof.wait("the first look at its file", lambda: require("stat -L" in calls.read_text(), "no look"))
            proof.quiet()
            Image.new("RGB", (320, 200), RED).save(box.cwd / "shot.png")
            proof.wait("the new picture over SSH", lambda: shows(RED))
            point = inside(code, 120, 110)
            proof.right(point)
            proof.context("code", point, "14-ssh-code")
            before = proof.objects().keys()
            proof.type("edit")
            proof.press("Return")
            proof.wait("Edit Here over SSH", created)
            proof.wait("the editor runs on the host", lambda: require(edited.exists() and edited.read_text(), "no editor"))
            proof.evidence("ssh", image_reloaded=True, edit_here=True)
            proof.press("ctrl+Escape", "ctrl+Escape")

            # The app's menu, by its key: a submenu and back, a command by what it is called, and no menu after Esc.
            beside = (6, 600, 280, 760)
            still = win.capture().crop(beside)
            proof.press("F10")
            # OCR misses the row that the cursor lights, which is the first one.
            proof.bar("15-app-menu", 20, ("New Note", "Go to", "File", "Edit", "View", "Draw", "Settings", "Quit"))
            proof.type("view")
            proof.press("Right")
            proof.shot("16-app-menu-view", lambda image: require(any("Zoom to Fit" in text for text, _ in text_lines(
                image, (280, 60, 700, win.canvas_height))), "no View menu beside it") or {})
            proof.press("Left", "Escape")
            proof.wait("Esc closed the app's menu", lambda: require(
                identical(still, win.capture().crop(beside)), "a menu is open"))
            proof.press("F10")
            proof.type("view")
            proof.press("Right")
            proof.type("las")
            proof.press("Return")
            proof.wait("Lasso Selection is on", lambda: require((config / "lasso-selection").read_text() == "1"
                                                                if (config / "lasso-selection").exists() else False, "off"))

            # The machine's menu stays while it lists its boards again, and says where the window is.
            host = win.width - 196
            proof.click(host, win.height - 16)
            proof.bar("17-machine", host, ("remote-host", "Connected", "Machines", "Add Machine", "Connection Settings"))
            proof.quiet()
            rows = proof.bar("18-machine-still-open", host, ("Boards", "Open Board"))
            _, y0, _, y1 = next(at for text, at in rows.items() if "Add Machine" in text)
            proof.click(host, (y0 + y1) / 2)
            proof.wait("Add Machine", lambda: require(any("Connect to a Machine" in text for text, _ in text_lines(
                win.capture(), (win.width // 2 - 240, 56, win.width // 2 + 240, 110))), "no sheet"))
            proof.press("Escape")

            # A click elsewhere only closes the menu of the zoom, and the one of a tab says what goes with it.
            zoom = win.width - 106
            proof.click(zoom, win.height - 16)
            proof.bar("19-zoom", zoom, ("Zoom In", "Zoom to Fit", "100%"))
            proof.click(empty[0], empty[1])
            proof.quiet()
            win.xdo("mousemove", "--window", win.id, 53, win.height - 16, "click", 3)
            proof.shot("20-tab", lambda image: require(any("Close Tab" in text for text, _ in text_lines(
                image, (60, win.canvas_height - 200, 420, win.canvas_height))), "no menu of the tab") or {})
            proof.press("Escape")

            # In a small window the menus and their submenus stay inside, and scroll.
            width, height = win.width, win.height
            win.xdo("windowsize", "--sync", win.id, 420, 330)
            win.width, win.height, win.canvas_height = 420, 330, 330 - 32
            proof.quiet()
            proof.press("F10")
            proof.bar("21-small-app-menu", 20, ("New Note",))
            proof.type("draw")
            proof.press("Right")
            proof.shot("22-small-submenu", lambda image: require(any("Rectangle" in text for text, _ in text_lines(
                image, (0, 0, 420, win.canvas_height))), "no Draw menu") or {})
            proof.press("Escape", "Escape")
            win.xdo("windowsize", "--sync", win.id, width, height)
            proof.evidence("bar", app_menu=True, machine=True, zoom=True, tab=True, small_window=True)
            proof.window.quit()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("viewer", "easld", "zmx", "out", "scratch-parent"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.set_defaults(terminal=False, terminal_regressions=False, notes_only=False, changes_only=False,
                        browser_only=False)
    args = parser.parse_args()
    for name in ("viewer", "easld", "zmx", "out", "scratch_parent"):
        if not getattr(args, name).is_absolute():
            parser.error(f"--{name.replace('_', '-')} must be absolute")
    for signum in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)),
               "Right-click menus on private X11", dict(ok=False, frames={}, cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
