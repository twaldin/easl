#!/usr/bin/env python3
"""Prove on private X11, easld and a page that Hyper (with or without Shift) points at a thing in a tile:
a click takes it into the prompt and the next one out, and nothing under the pointer hears of that."""

import argparse
from contextlib import ExitStack
import os
from pathlib import Path
import re
import signal
import sys

sys.dont_write_bytecode = True

import prove_m8_x11 as m8
from prove_live_web_x11 import page_point
from prove_m12_x11 import Replay
from prove_m9_x11 import PASTE_KEY
from prove_x11 import (SIGNALS, Window, config_dir, interrupts, isolate, match, owned_terminal_board, record, require,
                       software_display, until)

SOURCE = "".join(f"let row_{n} = {n};\n" for n in range(1, 41))
NOTE = "".join(f"- Step {n} of the plan\n" for n in range(1, 9))
# The page keeps in its state that it was clicked.
PAGE = """<title>Shop</title><style>body { margin: 0 }</style>
<button id="buy" style="position: absolute; left: 20px; top: 20px; width: 200px; height: 60px"
  onclick="canvasKit.setState('clicked', true)">Buy now</button>"""
LINE, ITEM, BUTTON = (120, 120), (100, 114), (120, 50)
HYPER = ("Control_L", "Alt_L", "Super_L")


class Pointing(Replay):
    def hold(self, down, chord):
        for key in chord if down else reversed(chord):
            self.window.xdo("keydown" if down else "keyup", key)

    def outline(self, image, tile, wide):
        """The first and the last row in `tile` that an outline at least `wide` crosses, or None."""
        x, y, w, h = map(round, self.rect(tile))
        rows = [row for row in range(y, y + h + 1)
                if sum(match(image.getpixel((at, row)), "selected") for at in range(x, x + w)) >= wide]
        return (rows[0], rows[-1]) if rows else None

    def point(self, label, tile, at, size):
        """With the chord down, what is at `at` has an outline of `size`, wide and high at 100%, and not all of the tile."""
        zoom = self.camera[0]
        self.move(at)

        def check(image):
            found = self.outline(image, tile, .9 * size[0] * zoom)
            require(found is not None and found[0] <= at[1] <= found[1] and found[1] - found[0] <= size[1] * zoom + 6,
                    f"{label}: the outline around {at} is {found}")
            return dict(at=at, rows=found)

        self.shot(label, check)

    def tap(self):
        self.window.xdo("click", 1)
        self.quiet()

    def dark(self, label, *tiles):
        self.shot(label, lambda image: require(not any(self.outline(image, tile, 40) for tile in tiles), "still outlined") or {})

    def paste(self, terminal, received, *wanted):
        """Just the things that the lines `wanted` name arrive in the terminal, in one paste."""
        self.click_tile(terminal, header=True)
        held = len(received.read_bytes())
        self.press(PASTE_KEY)

        def arrived():
            data = received.read_bytes()[held:]
            require(data.startswith(m8.OPEN) and data.endswith(m8.CLOSE), f"not one complete paste: {data!r}")
            named = [line for line in data.decode().split("\r") if re.match(r"\[\d+\] ", line)]
            require(len(named) == len(wanted) and all(map(re.fullmatch, wanted, named)), f"wrong mentions: {data.decode()!r}")
            return named
        return self.wait("the mentions in the terminal", arrived)


def journey(box, viewer, easld, receipt, save, *, zmx):
    for key in ("PATH", "LD_LIBRARY_PATH", "TESSDATA_PREFIX", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    os.environ.clear()
    os.environ.update(box.env)
    config, bindir = box.home / "desktop-config", box.home / ".local/bin"
    config_dir(config)
    bindir.mkdir(parents=True)
    (bindir / "zmx").symlink_to(zmx)
    (box.cwd / "plan.rs").write_text(SOURCE)
    received = box.home / "received"
    received.touch()
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, board, namespace, _ = host
        # The fixture's shell runs no command of its own; the terminal here has one.
        (box.home / "proof-shell").write_text("#!/bin/sh\nexec bash --norc --noprofile \"$@\"\n")
        display, env = software_display(box, stack, screen=(1280, 880))
        env = dict(env, PATH=f"{bindir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace), EASL_DESKTOP_CONFIG_DIR=str(config))
        proof = Pointing(box, endpoint, board, None, receipt, save)
        code = proof.create("code", (0, 0, 380, 300), path="plan.rs")
        note = proof.create("note", (420, 0, 280, 300), title="Plan", markdown=NOTE)
        page = proof.create("html", (740, 0, 300, 200), title="Shop", html=PAGE)
        terminal = proof.create("terminal", (0, 340, 380, 160), title="Reader", command=[
            "bash", "--norc", "-c", f"printf '\\033[?2004hREADY'; stty raw -echo; exec cat > '{received}'"])
        with box.child("point-at", viewer, "--socket", endpoint, "--board", board, "--no-recent", env=env) as (proc, proof.log):
            proof.window = Window(box, display, proc)
            proof.resize_for_drawing()
            until("live board ready", proc, lambda: require("board.get loaded " in proof.log.read_text(), "board not loaded"))
            footer = proof.window.capture()
            while match(footer.getpixel((4, proof.window.canvas_height - 1)), "background"):
                proof.window.canvas_height += 1

            def inside(id, point):
                x, y, _, _ = proof.rect(id)
                return tuple(round(at + proof.camera[0] * by) for at, by in zip((x, y), point))

            line = r"\[1\] code plan\.rs:(\d+)-\1 .*"
            button = r'\[{}\] dom canvas-kit://html/\S+ · #buy "Buy now" · html tile \S+'
            for zoom, chord in ((100, HYPER), (50, HYPER + ("Shift_L",))):
                proof.home() if zoom == 100 else proof.half()
                proof.hold(True, chord)
                proof.point(f"{zoom}-line", code, inside(code, LINE), (340, 20))
                proof.tap()
                proof.point(f"{zoom}-item", note, inside(note, ITEM), (240, 26))
                proof.tap()
                proof.point(f"{zoom}-button", page, page_point(proof, page, BUTTON), (200, 60))
                proof.tap()
                proof.hold(False, chord)
                proof.dark(f"{zoom}-released", code, note, page)
                all_three = proof.paste(terminal, received, line, r"\[2\] note \S+ .*list item, markdown line \d+.*", button.format(3))

                proof.hold(True, chord)
                proof.point(f"{zoom}-button-again", page, page_point(proof, page, BUTTON), (200, 60))
                proof.tap()
                proof.point(f"{zoom}-line-again", code, inside(code, LINE), (340, 20))
                proof.tap()
                proof.tap()
                proof.press("Escape")
                proof.dark(f"{zoom}-escape", code, note, page)
                proof.hold(False, chord)
                left = proof.paste(terminal, received, button.format(1))
                proof.evidence(f"{zoom}%", chord=chord, pasted=all_three, after_taking_the_line_out=left)
            state = proof.call("object.get", id=page)["object"]["props"].get("state")
            require(not state, f"the page heard of the clicks: {state}")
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
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)),
               "Pointing at things for the prompt on private X11", dict(ok=False, frames={}, cases={}, private_terminal={}),
               "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
