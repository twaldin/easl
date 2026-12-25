#!/usr/bin/env python3
"""Prove on private X11 and easld that questions are answered on their tiles: one with the mouse, one with the keyboard,
one that changed under its answer, and one dismissed and archived. The host's record of each is what counts."""

import argparse
from contextlib import ExitStack
import datetime
import os
from pathlib import Path
import signal
import subprocess
import sys

sys.dont_write_bytecode = True

import prove_m10_x11 as m10
import prove_m11_x11 as m11
from prove_work_panel_x11 import SCREEN, Proof
from prove_x11 import (SIGNALS, LiveWire, ask, card, interrupts, isolate, match, object_on, record, require, rpc,
                       save_json, seed, software_display, until)

# The title bar of a tile, with the edge above it.
HEADER = 27
CACHES = [("disk", "On disk", "Survives a restart, and costs a read for each miss."),
          ("memory", "In memory", "Fast, gone after a restart."), ("none", "No cache", None)]


def tiles():
    soon = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(minutes=48)
    # A closed question stays on the board only if it is kept.
    kept = dict(keep=True)
    return [
        ask("obj_mouse", (0, 0, 460, 404), "Which cache should the preview server use?", CACHES, "disk", **kept,
            asker=dict(name="Builder"), askConfidence=True, correct="disk", context=[dict(object="obj_plan")],
            expiresAt=soon.strftime("%Y-%m-%dT%H:%M:%SZ")),
        ask("obj_keys", (500, 0, 460, 344), "Ship the parser fix before the freeze?",
            [("now", "Ship it tonight", "The fix is small."), ("later", "Wait for Friday", None),
             ("never", "Drop the change", None)], "now", **kept, asker=dict(name="Planner")),
        ask("obj_words", (1000, 0, 460, 260), "What should the menu call this feature?", [], **kept,
            asker=dict(name="Writer")),
        ask("obj_drop", (0, 440, 460, 260), "Restart the build machine?", [("yes", "Restart it", None)], **kept,
            asker=dict(name="Operator")),
        ask("obj_late", (500, 440, 460, 200), "Keep the old logs?", [("yes", "Keep them", None)], **kept,
            asker=dict(name="Janitor"), expiresAt="2020-01-01T00:00:00Z"),
        card("obj_plan", "note", (1000, 440, 300, 160), 1, 1, title="Cache plan", markdown="Numbers for each cache."),
    ]


class Tiles(Proof):
    """Reads and presses the questions where the board shows them, at 100% zoom."""

    def place(self):
        """Finds where the board's own top left is on screen: 1 px outside the first title bar."""
        def probe():
            image = self.window.capture()
            bar = [[x for x in range(self.window.width) if match(image.getpixel((x, y)), "header")]
                   for y in range(70, self.window.height // 2)]
            top = next((y for y, row in enumerate(bar) if len(row) > 3 * 400), None)
            require(top is not None, "no title bars in a row")
            # Its corners are round.
            return bar[top + HEADER // 2][0] - 1, 70 + top - 1
        self.origin = self.wait("the tiles at 100%", probe)

    def rect(self, id):
        frame = object_on(self.endpoint, self.board, id)["frame"]
        left, top = (round(at + frame[axis]) for at, axis in zip(self.origin, "xy"))
        return left, top, round(left + frame["w"]), round(top + frame["h"])

    def look(self, name, crop, *phrases, without=()):
        """Where each of `phrases` is within `crop()`, once it shows them all and none of `without`."""
        def probe():
            area = crop()
            try:
                shown = list(m10.text_lines(self.window.capture(), area))
            except subprocess.TimeoutExpired as busy:
                raise AssertionError("the text was not read in time") from busy
            text = m11.normalized(" ".join(line for line, _ in shown))
            for phrase in without:
                require(m11.normalized(phrase) not in text, f"{phrase!r} still shows: {text}")
            return [m11.words(None, area, phrase, lines=shown) for phrase in phrases]
        return self.wait(f"{name} reads {phrases}", probe, timeout=40)

    def tile(self, id, *phrases, without=()):
        return self.look(f"the tile of {id}", lambda: self.rect(id), *phrases, without=without)

    def primary(self, id):
        """The solid button of the tile of `id`, once it can be pressed."""
        def probe():
            left, top, right, bottom = self.rect(id)
            image = self.window.capture()
            # The edge of a picked option is as bright, but only one line high.
            solid = [sum(match(image.getpixel((x, y)), "ink") for x in range(right - 115, right - 17)) > 60
                     for y in range(top, bottom)]
            rows = [y for y in range(1, len(solid) - 1) if all(solid[y - 1:y + 2])]
            require(len(rows) > 10, "nothing to press")
            return right - 60, top + (rows[0] + rows[-1]) // 2
        return self.wait(f"the button of {id}", probe)

    def props(self, id):
        return object_on(self.endpoint, self.board, id)["props"]

    def becomes(self, id, status):
        self.wait(f"{id} {status}", lambda: require(self.props(id)["status"] == status, self.props(id)["status"]))
        return self.props(id)

    def answered(self, id, **answer):
        stored = dict(self.becomes(id, "answered")["answer"])
        require(stored.pop("by") == dict(kind="user"), f"{id}: not the user's answer: {stored}")
        stored.pop("at")
        stored.pop("correct", None)
        require(stored == answer, f"{id}: the host recorded {stored}, not {answer}")
        return stored

    def writes(self):
        return [payload["params"] for _, kind, payload in self.wire.records()
                if kind == "request" and payload["method"] not in ("events.subscribe", "board.get")]


def with_mouse(proof):
    id = "obj_mouse"
    [option, sure, note] = proof.tile(id, "In memory", "Confidence", "Note")
    proof.tile(id, "Recommended", "Cache plan", "m left")
    proof.shot("open")
    proof.click(m10.center(option))
    # Where the slider goes from is where its label ends, and it stops short of the value.
    start, end = sure[2] + 12, proof.rect(id)[2] - 85
    proof.click((start + .7 * (end - start), m10.center(sure)[1]))
    proof.tile(id, "70%")
    proof.shot("picked")
    proof.click(m10.center(note))
    proof.window.xdo("type", "--delay", 25, "quiet 1 2 hours")
    proof.tile(id, "quiet 1 2 hours")
    at, rect = proof.primary(id), proof.rect(id)
    require(not proof.writes(), f"composing an answer wrote to the host: {proof.writes()}")
    # The host takes the answer, and the viewer has yet to hear of it: it waits a few seconds at most.
    proof.wire.hold_downstream()
    proof.click(at, times=2)

    def pressed():
        image = proof.window.capture()
        require(not match(image.getpixel((rect[2] - 108, at[1])), "ink"), "the button can still be pressed")
        return image

    sending = proof.wait("the answer is on its way", pressed)
    stored = proof.answered(id, option="memory", note="quiet 1 2 hours", confidence=.7)
    proof.wire.release_downstream()
    sending.save(proof.box.out / "sending.png")
    m11.words(sending, rect, "Sending")
    proof.tile(id, "Wrong", "On disk", "70% sure")
    proof.shot("wrong")
    require(len(proof.writes()) == 1, f"one answer went {len(proof.writes())} times")
    proof.case("mouse", answer=stored, writes=proof.writes())


def with_keys(proof):
    id = "obj_keys"
    before = len(proof.writes())
    left, top, *_ = proof.rect(id)
    proof.click((left + 230, top + 14))
    # The digits pick on the tile that is selected, where they would have zoomed the board.
    proof.press("3", "Up", "Tab")
    proof.window.xdo("type", "--delay", 25, "after 4 more tests")
    proof.tile(id, "after 4 more tests")
    proof.shot("keyboard")
    require(len(proof.writes()) == before, "composing an answer wrote to the host")
    proof.press("Return")
    stored = proof.answered(id, option="later", note="after 4 more tests")
    # The controls of a title bar lie over what it says at the right.
    proof.window.xdo("mousemove", "--window", proof.window.id, left + 230, top + 60)
    proof.tile(id, "Answered", "Wait for Friday", without=["Ship it tonight"])
    proof.shot("answered")
    require(len(proof.writes()) == before + 1, "one answer went more than once")
    proof.case("keyboard", answer=stored)


def changed(proof):
    id = "obj_words"
    before = len(proof.writes())
    left, top, *_ = proof.rect(id)
    proof.click((left + 230, top + 14))
    proof.press("Tab")
    proof.window.xdo("type", "--delay", 25, "Quiet hours")
    proof.tile(id, "Quiet hours")
    rev = object_on(proof.endpoint, proof.board, id)["rev"]
    rpc(proof.endpoint, "object.update", id=id, rev=rev, props=dict(question="What should the banner call this?"))
    proof.tile(id, "What should the banner call this", "Question changed", "Quiet hours")
    proof.shot("changed")
    proof.press("Return")
    proof.tile(id, "Quiet hours", without=["Question changed"])
    require(len(proof.writes()) == before and proof.props(id)["status"] == "open",
            "an answer composed for another question was sent")
    proof.press("Return")
    stored = proof.answered(id, note="Quiet hours")
    require(proof.writes()[-1]["rev"] == rev + 1, f"the answer went for another revision: {proof.writes()[-1]}")
    proof.case("changed", answer=stored)


def dismissed(proof):
    id = "obj_drop"
    [dismiss] = proof.tile(id, "Dismiss")
    proof.click(m10.center(dismiss))
    require("answer" not in proof.becomes(id, "cancelled"), "a dismissed question has an answer")
    proof.tile(id, "Cancelled", "Restart the build machine")
    proof.tile("obj_late", "Expired", "Keep the old logs")
    proof.shot("dismissed-and-expired")
    rect = left, top, right, bottom = proof.rect(id)
    [archive] = proof.look("the button of a closed tile", lambda: (left + 230, top + 60, right - 8, bottom - 8), "Archive")
    proof.click(m10.center(archive))
    proof.wait("the question is archived", lambda: require(
        proof.writes()[-1]["props"] == dict(archived=True), "nothing was asked of the host"))
    proof.look("where the question was", lambda: rect, without=["Restart the build machine"])
    proof.case("dismissed", writes=proof.writes()[-2:])


def journey(box, viewer, easld, receipt, save):
    for key in ("PATH", "LD_LIBRARY_PATH", "TESSDATA_PREFIX", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    # The look that people get, not the one that the older proofs measure.
    config = box.home / "desktop-config"
    config.mkdir()
    save_json(config / "settings.json", dict(serveAgents=False))
    os.environ.clear()
    os.environ.update(box.env)
    root = box.scratch / "board"
    root.mkdir()
    board = seed(box.home, root, tiles())
    endpoint = box.home / "s"
    with box.daemon("easld", easld, endpoint), ExitStack() as stack:
        display, env = software_display(box, stack, screen=SCREEN)
        env = dict(env, EASL_DESKTOP_CONFIG_DIR=str(config), SHELL="/bin/sh")
        rpc(endpoint, "board.open", root=str(root))
        proof = Tiles(box, env, display, board, endpoint, receipt, save)
        proof.wire = LiveWire(box.scratch / "viewer.sock", endpoint).start(box, stack)
        with proof.launch("ask-tile", viewer, "--socket", proof.wire.path):
            try:
                proof.press("4")
                proof.place()
                with_mouse(proof)
                with_keys(proof)
                changed(proof)
                dismissed(proof)
                proof.press("Escape", "2")
                middle = [n // 2 for n in SCREEN]

                def small():
                    image = proof.window.capture().crop((middle[0] - 200, middle[1] - 120, middle[0], middle[1]))
                    red, green = (sum(rgb[a] - max(rgb[b], rgb[c]) >= 30 for rgb in image.getdata())
                                  for a, b, c in ((0, 1, 2), (1, 0, 2)))
                    require(red and green, "a question at 25% does not show that its answer is wrong, and the right one")

                until("the board at 25%", proof.window.process, small)
                proof.shot("overview")
            except AssertionError:
                proof.shot("failed")
                raise
            proof.press("q")
            require(proof.window.process.wait(timeout=5) == 0, "the viewer did not quit")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("viewer", "easld", "out", "scratch-parent"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.set_defaults(terminal=False, terminal_regressions=False, notes_only=False, changes_only=False,
                        browser_only=False, html_video=False)
    args = parser.parse_args()
    for name in ("viewer", "easld", "out", "scratch_parent"):
        if not getattr(args, name).is_absolute():
            parser.error(f"--{name.replace('_', '-')} must be absolute")
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, journey, "questions answered on their tiles on private X11", dict(ok=False, cases={}),
               "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
