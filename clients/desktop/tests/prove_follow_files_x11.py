#!/usr/bin/env python3
"""Prove Follow Files against private X11 and easld."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import signal
import socket
import sys

sys.dont_write_bytecode = True

from prove_m12_x11 import Replay
from prove_x11 import (config_dir, TERMINAL_PROMPT, THEME, Window, interrupts, isolate, owned_terminal_board, record,
                       match, require, software_display, terminal_glyphs, until)

FIRST, SECOND, THIRD = "alpha.txt", "bravo.txt", "charlie.txt"
FIXTURES = {
    FIRST: (91, "alpha anchor: first range", "alpha row"),
    SECOND: (126, "bravo marker: changed lines beside the same terminal", "bravo revision"),
    THIRD: (74, "charlie anchor: the latest reported location after reading stays in view", "charlie response line"),
}
# A menu row's height.
ROW = 26
INK = tuple(255 if i >= 144 else 0 for i in range(256))
ACTIVE_INK = tuple(255 if i >= 208 else 0 for i in range(256))


def ink_box(image, rect, lookup=INK):
    bounds = image.crop(rect).convert("L").point(lookup).getbbox()
    return None if bounds is None else tuple(n + rect[i % 2] for i, n in enumerate(bounds))


def command(proof, label=None):
    win = proof.window
    left, bottom = 8 + 44 * 5, win.canvas_height - 4
    proof.click(left + 22, win.canvas_height + 32)

    def item(image):
        require(match(image.getpixel((left + 3, bottom - 7)), "floating"), "Object menu did not open")
        # The three Content Zoom rows come after it.
        below = bottom - 3 * ROW
        bounds = ink_box(image, (left + 5, below - 34, left + 130, below - 3), ACTIVE_INK)
        require(bounds and 50 <= bounds[2] - bounds[0] <= 115, f"Follow Files row not visible: {bounds}")
        # The checkmark is at the row's right end.
        marked = ink_box(image, (left + 344, below - 34, left + 376, below - 3), ACTIVE_INK) is not None
        return dict(command="Follow Files", bounds=bounds, marked=marked)

    info = proof.wait("Object > Follow Files", lambda: item(win.capture()))
    if label:
        proof.shot(label, item)
    x1, y1, x2, y2 = info["bounds"]
    proof.click((x1 + x2) // 2, (y1 + y2) // 2)
    return info["marked"]


def follower(proof, terminal, path, identifier=None):
    tiles = [tile for tile in proof.objects().values() if tile["props"].get("followOf") == terminal]
    if path is None:
        require(not tiles, f"unexpected follow tile: {tiles}")
        return
    require(len(tiles) == 1, f"expected exactly one follow tile: {tiles}")
    tile = tiles[0]
    require(tile["props"]["path"] == path, f"follow tile aimed at {tile['props']['path']!r}, not {path!r}")
    require(identifier is None or tile["id"] == identifier, "re-aim replaced the tile")
    return tile


def expect(proof, tile, name, label=None, *, edit=False, stable=None, held=False, history=False):
    x, y, w, h = proof.rect(tile)
    title = (x + 5, y + 4, x + min(w - 5, 156), y + 23)
    content = (x + 42, y + 52, x + w - 5, y + min(h - 4, 170))
    at, body, ordinary = FIXTURES[name]
    # Each reported line has a distinct width at the preview's 11 px monospace size.
    signatures = [len(f"{body} {at}") * 6.62]
    if held:
        signatures.append(len(f"{ordinary} {at}") * 6.62)

    def check(image):
        require(ink_box(image, title), "follow title is not visible")
        ink = ink_box(image, content)
        width = 0 if ink is None else ink[2] - ink[0]
        require(any(abs(width - width_at_aim) < 9 for width_at_aim in signatures),
                f"{body!r} not visible at its reported range: ink width {width}, expected {signatures}")
        if edit:
            marks = sum(image.getpixel((x + 2, yy))[:3] == THEME["muted"] for yy in range(y + 48, y + h - 4))
            require(marks >= 32, f"edit gutter not marked: {marks} pixels")
        if history:
            places = ink_box(image, (x + 4, y + 27, x + w - 5, y + 48))
            require(places and places[2] - places[0] > 160, "both recent places must remain visible")
        if stable is not None:
            require(proof.selected(image)["bounds"] == stable, "selection or camera moved during follow")
        return dict(path=name, visible_text=body if not held else ordinary, ink_width=width,
                    frame=(x, y, w, h), edit_marked=edit)

    if label:
        return proof.shot(label, check)
    return proof.wait(f"{name} and {body} visible", lambda: check(proof.window.capture()))


def report(proof, terminal, path, start, action="read", **fields):
    params = dict(tile=terminal, path=path, action=action, range=dict(start=start, end=start + 2), **fields)
    message = dict(id="proof-follow", method="follow.report", params=params)
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(4)
        client.connect(str(proof.host))
        client.sendall(json.dumps(message).encode() + b"\n")
        with client.makefile("rb") as wire:
            reply = json.loads(wire.readline(4096))
    require(reply.get("id") == message["id"] and reply.get("ok") is True, f"follow.report: {reply}")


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
    for name, (at, word, ordinary) in FIXTURES.items():
        (box.cwd / name).write_text("".join(f"{word if i == at else ordinary} {i}\n" for i in range(1, 241)),
                                    encoding="utf-8")
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, board, namespace, _ = host
        display, env = software_display(box, stack, screen=(1280, 880))
        env = dict(env, PATH=f"{bindir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace),
                   EASL_DESKTOP_CONFIG_DIR=str(config))
        proof = Replay(box, endpoint, board, None, receipt, save)
        term = proof.create("terminal", (0, 0, 360, 220), title="Builder")
        other = proof.create("terminal", (0, 355, 360, 180), title="Reviewer")
        proof.create("note", (915, 15, 110, 78), title="Anchor", markdown="Stationary")
        with box.child("follow-files", viewer, "--socket", endpoint, "--board", board, "--no-recent", env=env) as (proc, proof.log):
            proof.window = Window(box, display, proc)
            proof.resize_for_drawing()
            until("live board ready", proc, lambda: require("board.get loaded " in proof.log.read_text(), "board not loaded"))
            proof.home()
            tx, ty, tw, th = proof.rect(term)
            proof.wait("Builder's terminal is attached", lambda: terminal_glyphs(
                proof.window.capture(), (tx + 2, ty + 26, tx + tw - 2, ty + th - 2), TERMINAL_PROMPT))
            proof.click_tile(term)

            def focused():
                image = proof.window.capture()
                require(any(image.getpixel((tx + tw // 2, row)) == (138, 138, 138) for row in range(ty - 2, ty + 3)),
                        "Builder no longer has keyboard focus at its original position")

            proof.wait("Builder focused", focused)
            report(proof, term, FIRST, 91)
            first = follower(proof, term, FIRST)
            tile = first["id"]
            proof.initial[tile] = first
            expect(proof, tile, FIRST, "01-first-file")
            focused()

            report(proof, term, SECOND, 126, "edit", changes=[dict(start=127, end=128)])
            second = follower(proof, term, SECOND, tile)
            require(second["frame"] == first["frame"], "re-aim shifted the tile")
            expect(proof, tile, SECOND, "02-edit", edit=True)
            focused()
            proof.type("echo follow-focus-stayed")
            proof.press("Return")
            proof.wait("keyboard input stayed in Builder", lambda: require(
                (box.cwd / "live-output").is_file()
                and (box.cwd / "live-output").read_text().strip() == "follow-focus-stayed",
                "the focused terminal did not receive its command"))
            proof.press("ctrl+Escape")
            stable = proof.wait("Builder still selected", lambda: proof.selected(proof.window.capture())["bounds"])

            x, y, w, _ = proof.rect(tile)
            strip = (x + 4, y + 27, x + w - 5, y + 48)
            def old_place():
                bounds = ink_box(proof.window.capture(), strip)
                require(bounds and bounds[2] - bounds[0] > 160, f"expected two places in the history strip: {bounds}")
                return bounds[2] - 12, (bounds[1] + bounds[3]) // 2
            proof.click(*proof.wait("first place in follow history", old_place))
            proof.wait("history re-aimed the same tile", lambda: follower(proof, term, FIRST, tile))
            expect(proof, tile, FIRST, "03-history", stable=stable, history=True)

            # A real wheel action holds the preview while the daemon continues recording reports.
            proof.window.xdo("mousemove", "--window", proof.window.id, x + 120, y + 85, "click", 5)
            report(proof, term, THIRD, 74)
            follower(proof, term, THIRD, tile)
            revision = proof.call("board.get")["revision"]
            proof.wait("viewer received the held report", lambda: require(
                f"revision={revision} " in proof.log.read_text(), "viewer has not received the reported aim"))
            proof.quiet()
            expect(proof, tile, FIRST, stable=stable, held=True)
            expect(proof, tile, THIRD, stable=stable)

            marked = command(proof, "04-menu")
            proof.wait("turning off removes follow tile", lambda: (follower(proof, term, None), require(
                proof.objects()[term]["props"].get("follow") is False, "terminal still follows")))
            report(proof, term, FIRST, 91)
            follower(proof, term, None)
            require(proof.objects()[other]["props"].get("follow", True) is True, "other terminal was switched off")
            proof.press("ctrl+z")
            proof.wait("undo restores the follow tile", lambda: follower(proof, term, THIRD, tile))
            require(proof.objects()[term]["props"].get("follow", True) is True, "undo did not restore following")
            command(proof)
            proof.wait("turn off again", lambda: (follower(proof, term, None), require(
                proof.objects()[term]["props"].get("follow") is False, "terminal still follows")))
            unmarked = command(proof)
            require(marked and not unmarked, f"Follow Files checkmark: {marked} while on, {unmarked} while off")
            proof.wait("turn on", lambda: require(proof.objects()[term]["props"].get("follow") is True, "not enabled"))
            follower(proof, term, None)
            report(proof, term, FIRST, 91)
            new = follower(proof, term, FIRST)
            require(new["id"] != tile, "next report after enabling did not create a fresh tile")
            proof.initial[new["id"]] = new
            expect(proof, new["id"], FIRST, stable=stable)
            proof.click_tile(new["id"], header=True)
            proof.press("ctrl+BackSpace")
            proof.wait("manual delete stops following", lambda: (follower(proof, term, None), require(
                proof.objects()[term]["props"].get("follow") is False, "manual removal did not disable follow")))
            report(proof, other, SECOND, 126)
            follower(proof, other, SECOND)
            follower(proof, term, None)
            proof.evidence("follow", created=True, reaimed=True, edits=True, history=True,
                           held_while_reading=True, stable_selection_and_camera=True, keyboard_focus=True, per_terminal=True,
                           undo_restored=True, enabled_creates_on_report=True, manual_delete_disables=True)
            proof.window.quit()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("viewer", "easld", "zmx", "out", "scratch-parent"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.set_defaults(terminal=False, terminal_regressions=False, notes_only=False, changes_only=False,
                        browser_only=False, html_video=False)
    args = parser.parse_args()
    for name in ("viewer", "easld", "zmx", "out", "scratch_parent"):
        if not getattr(args, name).is_absolute():
            parser.error(f"--{name.replace('_', '-')} must be absolute")
    for signum in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)),
               "Follow Files on private X11", dict(ok=False, frames={}, cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
