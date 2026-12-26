#!/usr/bin/env python3
"""Replay M9 on private Xvfb, easld and zmx with the M8 proof dependencies."""

import argparse
import csv
from contextlib import ExitStack
from io import BytesIO
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import time

from PIL import ImageOps

sys.dont_write_bytecode = True

import prove_m8_x11 as m8
from prove_m7_x11 import MENU
from prove_attention_x11 import AttentionWire
from prove_x11 import (config_dir, 
    LiveWire, SIGNALS, TERMINAL_PROMPT, TILE_HEADER, Window, active_tab, identical, interrupts, isolate,
    match, owned_terminal_board, owned_terminal_pid, quiet, record, require, rpc, sha256,
    software_display, switcher_state, tab_chips, terminal_glyphs, until,
)

ZOOM_KEY = "ctrl+shift+F8"
PASTE_CHORD = "Ctrl+Alt+Shift+Super+V"
ZOOM_CHORD = "Ctrl+Shift+F8"
SAFE_NOTICE = "Pasted objects. Omitted 4 kinds of settings. Skipped 1 object."
PASTE_KEY = "ctrl+alt+shift+super+v"
NOTES = (
    ("Alpha", "Ledger entry 101", (52, 75, 164, 105)),
    ("Bravo", "Ledger entry 102", (260, 75, 164, 105)),
    ("Charlie", "Ledger entry 103", (470, 75, 164, 105)),
    ("Delta", "Ledger entry 104", (52, 235, 164, 105)),
    ("Echo", "Ledger entry 105", (260, 235, 164, 105)),
)


def read_ink(image, *, page=7, tsv=False):
    ink = ImageOps.invert(image.convert("L"))
    ink = ImageOps.expand(ink.resize((4 * ink.width, 4 * ink.height)), border=16, fill=245)
    with BytesIO() as png:
        ink.save(png, format="PNG")
        command = ["tesseract", "stdin", "stdout", "--psm", str(page)]
        if tsv:
            command.append("tsv")
        read = subprocess.run(command, input=png.getvalue(), env=dict(os.environ, OMP_THREAD_LIMIT="1"),
                              capture_output=True, timeout=20, check=True)
    return read.stdout.decode().strip()


def canvas_clipboard(objects, **metadata):
    return "easl-canvas:1\n" + json.dumps(dict(objects=objects, **metadata))


class Replay(m8.Replay):
    def zoom_is(self, image, tile, percent):
        bounds = self.outline(image)
        width = self.initial[tile]["frame"]["w"] * percent / 100
        require(bounds is not None and abs(bounds[2] - bounds[0] - width) <= 4,
                f"selected {tile} should span {width:.1f}px at {percent}%: {bounds}")
        return dict(bounds=bounds, zoom_percent=percent)

    def long_menu(self, name, action, chord, label):
        win = self.window
        index, count, rows = MENU[name]
        left, row = 8 + 44 * index, rows[action]
        self.click(left + 22, win.height - 10)

        def check(image):
            bottom = win.canvas_height - 5
            top = bottom - 8
            pixels = image.load()
            require(match(pixels[left + 3, top], "floating"), f"{name} menu is closed")
            right = next((x for x in range(left + 190, win.width) if match(pixels[x, top], "edge")), None)
            require(right is not None, f"{name} menu has no right border")
            while top and match(pixels[left + 3, top - 1], "floating"):
                top -= 1
            bands = []
            for y in range(top, bottom):
                if sum(min(pixels[x, y]) >= 65 for x in range(left + 12, left + 170)) >= 3:
                    if not bands or y - bands[-1][1] > 4:
                        bands.append([y, y])
                    else:
                        bands[-1][1] = y
            require(len(bands) == count, f"{name} rows: {bands}")
            first, last = bands[row]
            y = (first + last) // 2
            # Clear of the scroll bar at the right. OCR takes an 8 for an s, and can see a stroke in the space between.
            text = read_ink(image.crop((left + 7, y - 9, right - 4, y + 10)))
            plain = lambda text: re.sub(r"[^\w+%.]", "", text)
            actual, expected = plain(text.replace("|", "l").replace("Fs", "F8")), plain(action + chord)
            require(actual == expected, f"{name} row must show the full {action!r} and {chord!r}; OCR read {text!r}")
            return dict(label=action, chord=chord, ocr=text, row=y, menu_width=right - left)

        self.shot(label, check)
        self.click(left + 50, self.receipt["frames"][label]["row"])

    def viewer_at(self, snapshot):
        prefix = f"board.get loaded board={snapshot['board']} revision={snapshot['revision']} "
        self.wait("viewer read the current board revision", lambda: require(
            any(line.startswith(prefix) for line in self.log.read_text().splitlines()), prefix))
        quiet(self.window.process)

    def rapid_history(self, tile):
        self.home()
        self.pick(tile, header=True)
        before = m8.visible_state(self.objects())
        self.press("ctrl+d")
        _, copies, _ = self.copies(before, [tile])
        copy, = copies
        self.shot("n2-duplicate-before-replay", self.selected)
        self.viewer_at(self.call("board.get"))
        start = len(self.wire.records())
        methods = ["board.undo", "board.redo", "board.undo"]
        self.wire.gate_next_reply("board.get")
        self.press("ctrl+z")

        def refresh_held():
            records = self.wire.records()[start:]
            undo = next((p for _, kind, p in records if kind == "request" and p["method"] == methods[0]), None)
            require(undo, "first Undo did not reach the host")
            refresh = next((p for _, kind, p in records if kind == "request" and p["method"] == "board.get"), None)
            reply = next((p for _, kind, p in records if kind == "held" and refresh and p["id"] == refresh["id"]), None)
            require(reply and reply["ok"] and copy not in {o["id"] for o in reply["result"]["objects"]},
                    "the post-Undo snapshot is not being held")
            return reply

        held = self.wait("hold the real refresh after Undo commits", refresh_held)
        try:
            old = self.receipt["frames"]["n2-duplicate-before-replay"]["bounds"]
            self.press("ctrl+shift+z", "ctrl+z", "Right")

            def processed(image):
                bounds = self.outline(image)
                require(bounds is not None and all(abs(a - b - d) <= 2 for a, b, d in
                                                   zip(old, bounds, (64, 0, 64, 0))),
                        "the viewer has not processed the keys while still showing the held snapshot")
                return dict(bounds=bounds, withheld_revision=held["result"]["revision"])

            self.shot("n2-undo-redo-keys-while-refresh-held", processed)
        finally:
            self.wire.release()

        def deliveries():
            asks = self.requests(start, set(methods))
            require([request["method"] for _, request in asks] == methods,
                    f"rapid replay lost or reordered a key: {asks}")
            ids = {(c, p["id"]) for c, p in asks}
            results = [p for c, k, p in self.wire.records()[start:] if k == "reply" and (c, p["id"]) in ids]
            require(len(results) == len(methods) and all(reply.get("ok") and reply["result"]["pushed"] for reply in results),
                    f"a replay did not commit: {results}")
            require(results[0]["result"]["deleted"] == results[2]["result"]["deleted"] == [copy]
                    and [o["id"] for o in results[1]["result"]["changed"]] == [copy],
                    f"Undo/Redo replayed the wrong edit: {results}")
            return [p["result"]["step"] for p in results]

        steps = self.wait("rapid Undo/Redo/Undo all commit in order", deliveries)
        self.state_is(before, "rapid replay restores the fixture")
        self.viewer_at(self.call("board.get"))
        require(len(self.requests(start, set(methods))) == len(methods), "an extra replay was sent")
        self.shot("n2-rapid-replay-restores-board", self.deselected)
        self.evidence("N2", requests=methods, steps=steps, held_board_get_id=held["id"], duplicate=copy)

    def dock_words(self, image):
        x, y, *_ = box = self.in_dock(image)
        text = read_ink(image.crop(box), page=11, tsv=True)
        return [(row["text"], x + (int(row["left"]) - 16) / 4, y + (int(row["top"]) - 16) / 4,
                 int(row["width"]) / 4, int(row["height"]) / 4)
                for row in csv.DictReader(text.splitlines(), delimiter="\t") if row["text"]]

    def more(self, image, count):
        words = self.dock_words(image)
        for (number, x, y, _, h), (text, right, same_y, w, _) in zip(words, words[1:]):
            if number in (f"+{count}", str(count)) and text == "more" and abs(y - same_y) < 5:
                return dict(hidden=count, click=[round((x + right + w) / 2), round(y + h / 2)])
        for word, x, y, w, h in words:
            if word == f"+{count}more":
                return dict(hidden=count, click=[round(x + w / 2), round(y + h / 2)])
        raise AssertionError(f"did not see +{count} more on the dock: {words}")

    def hidden_rows(self, image, names, known=("Delta", "Echo")):
        words = self.dock_words(image)
        first = {name: min(((x, y, h) for word, x, y, _, h in words if word == name), default=None)
                 for name in known}
        require({name for name, location in first.items() if location} == set(names), f"wrong hidden chips: {words}")
        xs, ys = zip(*((first[name][0], round(first[name][1] + first[name][2] / 2)) for name in names))
        require(list(ys) == sorted(ys), f"overflow chips are out of order: {first}")
        clicks = []
        for x, y in zip(map(round, xs), ys):
            right = next((at for at in range(x, self.dock(image)[2] - 4)
                          if all(match(image.getpixel((at + d, y)), "floating") for d in range(4))), None)
            require(right is not None, f"no right edge on the hidden chip at {y}")
            clicks.append([right - 17, y])
        return dict(titles=list(names), remove=clicks)

    def scroll_mentions(self, notes):
        titles = ("Foxtrot", "Golf", "Hotel", "India")
        extra = [self.create("note", (52 + (i % 3) * 208, 345 + (i // 3) * 80, 164, 70),
                             title=title, markdown="Overflow fixture") for i, title in enumerate(titles)]
        self.home()
        self.pick(*notes, *extra, header=True)
        self.ids(set(notes) | set(extra))
        self.press("ctrl+shift+m")
        self.shot("m1-nine-chips-collapsed", lambda im: self.more(im, 6))
        self.click(*self.receipt["frames"]["m1-nine-chips-collapsed"]["click"])
        hidden = ("Delta", "Echo", *titles)
        top, bottom = hidden[:3], hidden[-3:]
        before = self.shot("m1-overflow-top", lambda im: self.hidden_rows(im, top, hidden))
        area = (0, 32, before.width, self.view(before))
        y = self.receipt["frames"]["m1-overflow-top"]["remove"][1][1]
        self.window.xdo("mousemove", "--window", self.window.id, 190, y)

        def check(names):
            def read(image):
                require(identical(before.crop(area), image.crop(area)), "wheel moved the canvas under the overflow list")
                return self.hidden_rows(image, names, hidden) | dict(identical_canvas_region=area)
            return read

        self.window.xdo("click", 4)
        self.shot("m1-wheel-at-top-edge", check(top))
        self.window.xdo("click", "--repeat", 2, 5)
        self.shot("m1-wheel-to-bottom", check(bottom))
        self.window.xdo("click", 5)
        self.shot("m1-wheel-at-bottom-edge", check(bottom))
        self.window.xdo("click", "--repeat", 2, 4)
        self.shot("m1-wheel-back-to-top", check(top))
        self.menu("Edit", "Clear Mentions")
        self.shot("m1-overflow-cleared", lambda im: self.chips(im, 0))
        self.evidence("M1/N3", chips=9, first_page=top, last_page=bottom, identical_canvas_region=area)

    def mentions(self, notes, terminal, sessions, received):
        self.home()
        self.wait("owned terminal is attached", lambda: owned_terminal_pid(
            sessions(), self.box.home, self.board, terminal, 1))
        x, y, w, h = self.rect(terminal)
        crop = (x + 2, y + TILE_HEADER, x + w - 2, y + h - 2)
        self.shot("n5-pty-bracketed-paste-enabled", lambda im: dict(terminal_ink=
                  terminal_glyphs(im, crop, TERMINAL_PROMPT).histogram()[255]))
        self.pick(*notes, header=True)
        self.ids(set(notes))
        start = len(self.wire.records())
        self.press("ctrl+shift+m")
        self.shot("n6-collapsed-shows-two-hidden-chips", lambda im: self.more(im, 2))
        self.click(*self.receipt["frames"]["n6-collapsed-shows-two-hidden-chips"]["click"])
        self.shot("n6-overflow-shows-fourth-and-fifth", lambda im: self.hidden_rows(im, ("Delta", "Echo")))
        self.click(*self.receipt["frames"]["n6-overflow-shows-fourth-and-fifth"]["remove"][0])
        self.shot("n6-fourth-removed-fifth-retained", lambda im: self.hidden_rows(im, ("Echo",)))
        row = self.receipt["frames"]["n6-fourth-removed-fifth-retained"]["remove"][0][1]
        self.click(self.dock(self.window.capture())[2] - 36, row)
        self.shot("n6-collapsed-shows-one-hidden-chip", lambda im: self.more(im, 1))

        self.pick(terminal, header=True)
        self.press("1")
        self.shot("n5-terminal-selected-at-10-percent", lambda im: self.zoom_is(im, terminal, 10))
        require(not received.read_bytes(), "the fixture PTY already has input before Paste Mentions")
        self.long_menu("Edit", m8.PASTE, PASTE_CHORD, "n3-edit-full-label-and-chord")

        expected = [(id, title, body) for id, (title, body, _) in zip(notes, NOTES) if title != "Delta"]

        def pasted(entries, offset=0):
            data = received.read_bytes()[offset:]
            require(data.startswith(m8.OPEN) and data.endswith(m8.CLOSE), f"not one complete paste: {data!r}")
            require(data.count(m8.OPEN) == data.count(m8.CLOSE) == 1, "there must be just one bracketed paste")
            block = data[len(m8.OPEN):-len(m8.CLOSE)]
            header = f'<canvas-mentions board="{self.board}" root="{self.box.cwd}">\r'.encode()
            require(block.startswith(header) and block.endswith(b"</canvas-mentions>\r") and b"\x1b" not in block,
                    f"not one inert mention block: {block!r}")
            rows = [line for line in block.decode().split("\r") if re.match(r"^\[\d+\] ", line)]
            lines = [f'[{i}] note {id} "{title}"\r    {body}\r' for i, (id, title, body) in enumerate(entries, 1)]
            require(rows == [line.split("\r", 1)[0] for line in lines] and all(line.encode() in block for line in lines),
                    f"wrong remaining mentions or bodies: {block!r}")
            return data

        data = self.wait("one PTY paste containing exactly Alpha, Bravo, Charlie and Echo", lambda: pasted(expected))
        self.shot("n5-single-paste-consumes-chips-at-10-percent",
                  lambda im: self.zoom_is(im, terminal, 10) | self.chips(im, 0))
        quiet(self.window.process)
        require(received.read_bytes() == data, "extra PTY bytes followed the bracketed paste")
        require(not self.requests(start, m8.m7.TRAY_WRITES | {"agent.prompt"}) and not self.call("tray.list")["mentions"],
                "local Paste Mentions sent an agent Prompt or changed the host tray")
        capture = "n5-n6-paste-pty.bin"
        (self.box.out / capture).write_bytes(data)
        self.evidence("R1-N5/R1-N6", terminal=terminal, zoom_percent=10, removed=notes[3],
                      delivered=[id for id, _, _ in expected], framed_pastes=1, extra_bytes=0, raw_capture=capture)

        started = time.monotonic()
        self.press("Home")

        def live(image):
            return self.zoom_is(image, terminal, 100) | dict(
                terminal_ink=terminal_glyphs(image, crop, TERMINAL_PROMPT).histogram()[255])

        until("live terminal at 100% within 1.5 s", self.window.process, lambda: live(self.window.capture()), timeout=1.5)
        preview_ms = round((time.monotonic() - started) * 1000, 1)
        self.shot("s2-live-preview-back-at-100-percent", live)
        self.pick(notes[0], header=True)
        self.press("ctrl+shift+m")
        started = time.monotonic()
        self.press(PASTE_KEY)
        second = until("second framed paste at 100% within 1.5 s", self.window.process,
                       lambda: pasted(expected[:1], len(data)), timeout=1.5)
        second_ms = round((time.monotonic() - started) * 1000, 1)
        self.shot("s2-second-paste-at-100-percent", lambda im: self.chips(im, 0))
        self.evidence("S2-attach", preview_ms=preview_ms, second_paste_ms=second_ms)

        self.pick(notes[0], header=True)
        self.press("ctrl+shift+m")
        self.pick(terminal, header=True)
        self.press(*("Right",) * 16)
        self.shot("n1-terminal-offscreen-at-100-percent", lambda im: self.deselected(im) | self.zoom_status(im, 100))
        self.press(PASTE_KEY)
        third = self.wait("offscreen terminal received the framed paste",
                          lambda: pasted(expected[:1], len(data) + len(second)))
        self.shot("n1-offscreen-terminal-paste-consumed", lambda im: self.chips(im, 0))
        require(received.read_bytes() == data + second + third, "extra PTY bytes after second or offscreen paste")
        self.evidence("N1", offscreen_zoom_percent=100, framed_pastes=3)

    def zoom_status(self, image, percent):
        y = self.window.canvas_height
        status = read_ink(image.crop((12, y + 4, 560, y + 23)))
        require(re.search(rf"\b{percent}\s*%", status), f"expected zoom {percent}%: {status!r}")
        return dict(zoom_percent=percent, status=status)

    def paste_back(self):
        self.home()
        self.press("Escape", "Right")
        quiet(self.window.process)
        before = m8.visible_state(self.objects())
        area = (0, 40, self.window.width, 210)
        origin = self.shot("n9-panned-viewport-before-paste", self.deselected).crop(area)
        fixtures = [dict(id=f"fixture-{i}", type="note", rev=1, frame=dict(x=x, y=0, w=192, h=112),
                         props=dict(title=f"Paste marker {i}", markdown=f"Distant ledger {i}"))
                    for i, x in enumerate((-600, 600))]
        self.set_clip(canvas_clipboard(fixtures))
        self.press("ctrl+v")

        def reveal(image):
            bounds = self.outline(image)
            require(bounds is not None and bounds[2] - bounds[0] >= 700 and not identical(origin, image.crop(area)),
                    f"the spread-out pasted tiles were not both revealed in a changed viewport: {bounds}")
            return dict(bounds=bounds)

        self.shot("n9-paste-reveals-both-distant-tiles", reveal)
        after = m8.visible_state(self.objects())
        new = after.keys() - before.keys()
        require(len(new) == 2 and before.items() <= after.items(), "paste did not add exactly the two distant tiles")
        self.press("ctrl+bracketleft")

        def back(image):
            require(identical(origin, image.crop(area)), "Back did not restore the pre-paste pan and zoom")
            return dict(restored_region=area)

        self.shot("n9-back-restores-pre-paste-viewport", back)
        require(m8.visible_state(self.objects()) == after, "Back changed the board instead of the viewport")
        self.evidence("R1-N9", pasted=sorted(new), back_kept_the_tiles=True, identical_canvas_region=area)

    def clipboard_props(self, sources, other_board):
        source_board = self.board

        def snapshot_props(ids):
            rows = [self.call("object.get", id=id)["object"] for id in ids]
            return {(o["type"], o["props"].get("path")): o["props"] for o in rows}

        originals = snapshot_props(sources)
        code = ("code", "sample.txt")
        html, browser = ("html", None), ("browser", None)
        external, = originals.keys() - {code, html, browser}
        require(originals[code]["ref"] == "main" and originals[code].get("refSha") and
                originals[html]["allowNetwork"] is True and originals[html]["root"] == str(self.box.scratch / "worktree") and
                originals[browser]["profile"] == "replay-profile", f"clipboard fixture lost the props to prove: {originals}")

        def paste(label, trusted):
            before = m8.visible_state(self.objects())
            start = len(self.wire.records())
            self.press("ctrl+v")
            _, reply = self.wait("one paste batch", lambda: self.exchange(start, "object.batch"))
            require(reply["ok"], f"paste was not atomic: {reply}")
            after = m8.visible_state(self.objects())
            added = after.keys() - before.keys()
            require(before.items() <= after.items() and len(added) == (4 if trusted else 3),
                    f"wrong paste results on {self.board}: {added}")
            props = snapshot_props(added)
            if trusted:
                require(originals == props, f"same-board copy changed host-owned tiles: {props}")
            else:
                require(props.keys() == {code, html, browser} and external not in props
                        and props[html]["html"] == originals[html]["html"] and props[browser]["url"] == "about:blank"
                        and not any(key in props[html] for key in ("root", "allowNetwork"))
                        and "profile" not in props[browser] and not any(k in props[code] for k in ("ref", "refSha")),
                        f"foreign paste granted a capability, kept an out-of-root path, or changed the safe content: {props}")
            notice = "Pasted objects." if trusted else SAFE_NOTICE
            self.shot(label, lambda im: self.selected(im) | self.footer_says(im, notice))
            return dict(board=self.board, created=sorted(added), notice=notice,
                        persisted=[dict(type=kind, props=props[kind, path]) for kind, path in sorted(props)])

        self.home()
        self.pick(*sources, header=True)
        self.ids(set(sources))
        self.press("ctrl+c")

        def own_copy():
            text = self.clip()
            require(text.startswith("easl-canvas:1\n"), "Ctrl+C did not publish canvas clipboard data")
            payload = json.loads(text.split("\n", 1)[1])
            require("sourceBoard" not in payload and {o["id"] for o in payload["objects"]} == set(sources),
                    f"copy did not publish all four source tiles: {payload}")
            return text, payload

        text, payload = self.wait("viewer owns the four copied tiles", own_copy)
        same = paste("s2-same-board-copy-paste-preserves-props", True)
        self.press("ctrl+shift+o")
        self.type("M9 transfer")

        def chooser(image):
            state = switcher_state(self.window, image)
            require(state and len(state["rows"]) == 1 and state["focused"] == 0,
                    f"the destination board is not the sole focused chooser row: {state}")
            return state

        def tab(index):
            def active(image):
                tabs = list(tab_chips(self.window, image))
                require(len(tabs) == 2 and active_tab(self.window, image)[0] == tabs[index][1],
                        f"tab {index + 1} is not active: {tabs}")
                return dict(active_tab=index + 1)
            return active

        self.shot("s2-open-other-board-in-same-viewer", chooser)
        self.press("Return")
        self.board = other_board
        self.viewer_at(self.call("board.get"))
        self.shot("s2-other-board-tab-active", tab(1))
        self.expect_text(text)
        cross = paste("s2-cross-board-copy-filters-and-explains", False)
        self.press("ctrl+1")
        self.board = source_board
        self.shot("s2-return-to-source-board", tab(0))
        self.home()
        for obj in payload["objects"]:
            if obj["type"] == "browser":
                obj["props"]["profile"] = "forged-profile"
        self.set_clip(canvas_clipboard(**payload))
        foreign = paste("s2-forged-same-board-text-filters-and-explains", False)
        self.evidence("S2", same_board=same, cross_board=cross, forged_same_board=foreign)

        def fixture(id, kind, **props):
            return dict(id=id, type=kind, rev=1,
                        frame=dict(x=40, y=60, w=165, h=120), props=props)

        for obj in payload["objects"]:
            if obj["type"] == "html":
                obj["props"]["foreignSetting"] = True
        payload["objects"] += [fixture("foreign-unknown", "unknown"),
                               fixture("foreign-file", "browser", url="file:///not-a-public-url")]
        payload.update(terminals=2, questions=3)
        self.set_clip(canvas_clipboard(**payload))
        before = set(self.objects())
        self.press("ctrl+v")
        all_categories = "Pasted objects. Omitted 5 kinds of settings. Skipped 8 objects."

        def unclipped(image, notice):
            require(self.window.width == 960, "footer fixture must run at 960 px")
            footer = self.footer(image)
            low, high = footer.crop((footer.width - 64, 0, footer.width, footer.height)).convert("L").getextrema()
            require(high - low <= 2, "footer ink reaches the clipping edge")
            return self.footer_says(image, notice)

        self.shot("s1-all-foreign-categories-fit", lambda im: unclipped(im, all_categories))
        require(len(set(self.objects()) - before) == 3, "all-category clipboard pasted more than its three safe tiles")

        before = set(self.objects())
        self.set_clip(canvas_clipboard([fixture("foreign-keyed-note", "note", key="private-foreign-identity")]))
        self.press("ctrl+v")

        def only_key():
            added = [o for id, o in self.objects().items() if id not in before]
            require(len(added) == 1 and added[0]["type"] == "note" and "key" not in added[0]["props"],
                    "key-only foreign tile did not paste with its identity removed")
            return added[0]["id"]

        id = self.wait("paste adds the key-only note without its key", only_key)
        self.shot("s1-foreign-key-is-not-an-omission", lambda im: unclipped(im, "Pasted objects."))
        self.evidence("S1-footer", width=self.window.width, all_categories=all_categories, key_only=id)


def journey(box, viewer, easld, receipt, save, *, zmx):
    receipt["executables"] = {name: sha256(path) for name, path in
                              (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    bin_dir = box.home / ".local/bin"
    bin_dir.mkdir(parents=True)
    (bin_dir / "zmx").symlink_to(zmx)
    config = box.home / "m9-config"
    config_dir(config)
    modifiers = dict(control=True, shift=True, alt=False, platform=False, function=False)
    (config / "shortcuts.json").write_text(json.dumps(dict(overrides={m8.ZOOM_ID: dict(key="f8", modifiers=modifiers)})),
                                           encoding="utf-8")
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, board, namespace, sessions = host
        received, _ = m8.private_reader(box)
        display, env = software_display(box, stack)
        env = dict(env, PATH=f"{bin_dir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace),
                   EASL_DESKTOP_CONFIG_DIR=str(config))
        wire = LiveWire(box.home / "viewer.sock", endpoint).start(box, stack)
        replay = Replay(box, endpoint, board, wire, receipt, save)
        notes = [replay.create("note", rect, title=title, markdown=body) for title, body, rect in NOTES]
        anchor = notes[2]

        def launch(name, *, recent=False, restore=False):
            options = () if recent else ("--no-recent",)
            proc, replay.log = stack.enter_context(box.child(name, viewer, "--socket", replay.wire.path,
                                                            "--board", board, *options, env=env))
            replay.window = Window(box, display, proc)
            if not restore:
                replay.home()
            return proc

        fresh = launch("m9-viewer-fresh")
        replay.pick(anchor, header=True)
        replay.press("ctrl+0", "ctrl+equal", "ctrl+equal")
        replay.shot("n1-fresh-profile-caps-at-100", lambda im: replay.zoom_is(im, anchor, 100))
        replay.long_menu("View", m8.ZOOM_LABEL, ZOOM_CHORD, "n3-view-full-label-and-chord")
        replay.press("ctrl+equal", "ctrl+equal")
        replay.shot("n1-toggle-enabled-125", lambda im: replay.zoom_is(im, anchor, 125))
        replay.window.quit()

        reopened = launch("m9-viewer-reopened")
        replay.pick(anchor, header=True)
        replay.press("ctrl+0", "ctrl+equal", "ctrl+equal")
        replay.shot("n1-reopened-still-allows-125", lambda im: replay.zoom_is(im, anchor, 125))
        replay.press(ZOOM_KEY, ZOOM_KEY, "ctrl+0", "ctrl+equal", "ctrl+equal")
        replay.shot("cr-zoom-reenabled-during-clamp", lambda im: replay.zoom_is(im, anchor, 125))
        replay.press(ZOOM_KEY)
        replay.shot("n1-disabling-clamps-to-100", lambda im: replay.zoom_is(im, anchor, 100))
        quiet(reopened)
        replay.press("ctrl+equal", "ctrl+equal")
        replay.shot("n1-disabled-zoom-stays-at-100", lambda im: replay.zoom_is(im, anchor, 100))
        replay.evidence("R1-N1", fresh_pid=fresh.pid, reopened_pid=reopened.pid,
                        zoom_percent=[100, 125, 125, 100, 100])
        replay.window.quit()

        launch("m9-viewer-saves-viewport", recent=True)
        replay.press(ZOOM_KEY, "ctrl+equal", "ctrl+equal")
        replay.shot("n8-save-view-at-125-percent", lambda im: replay.zoom_status(im, 125))
        replay.window.quit()
        saved, = (config / "viewports").glob("*.json")
        data = saved.read_bytes()
        require(json.loads(data)["zoom"] == 1.25, f"expected saved zoom 1.25: {data}")
        launch("m9-viewer-restores-viewport", recent=True, restore=True)
        replay.shot("n8-relaunch-restores-125-percent", lambda im: replay.zoom_status(im, 125))
        replay.window.quit()
        require(saved.read_bytes() == data, "saved view changed without navigation")
        (config / "allow-zoom-past-100").write_text("0", encoding="ascii")
        launch("m9-viewer-clamps-saved-viewport", recent=True, restore=True)
        replay.viewer_at(replay.call("board.get"))
        quiet(replay.window.process)
        replay.shot("n8-disabled-relaunch-clamps-to-100-percent", lambda im: replay.zoom_status(im, 100))
        replay.evidence("N8", saved_zoom=1.25, restored_zoom=1.25, clamped_zoom=1.0)
        replay.rapid_history(anchor)
        terminal = replay.create("terminal", (510, 222, 320, 220), title="M9 private PTY")
        replay.mentions(notes, terminal, sessions, received)
        replay.evidence("R1-N3", edit=dict(label=m8.PASTE, chord=PASTE_CHORD),
                        view=dict(label=m8.ZOOM_LABEL, chord=ZOOM_CHORD))
        replay.scroll_mentions(notes)
        replay.paste_back()
        replay.window.quit()

        code_path = box.cwd / "sample.txt"
        worktree = box.scratch / "worktree"
        outside = worktree / "outside.txt"
        code_path.write_text("Committed clipboard fixture.\n", encoding="utf-8")
        git_env = dict(box.env, GIT_AUTHOR_NAME="Proof", GIT_AUTHOR_EMAIL="proof@example.invalid",
                       GIT_COMMITTER_NAME="Proof", GIT_COMMITTER_EMAIL="proof@example.invalid",
                       GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null")
        for args in (("init", "-q", "-b", "main"), ("add", code_path.name), ("commit", "-qm", "Clipboard fixture"),
                     ("worktree", "add", "-q", "--detach", str(worktree))):
            subprocess.run(("git", *args), cwd=box.cwd, env=git_env, check=True, timeout=4)
        outside.write_text("Outside the source board.\n", encoding="utf-8")
        source_specs = (
            ("html", (64, 480, 180, 100), dict(html="<p>Static clipboard fixture</p>", root=str(worktree), allowNetwork=True)),
            ("browser", (255, 480, 180, 100), dict(url="about:blank", profile="replay-profile")),
            ("code", (446, 480, 180, 100), dict(path=code_path.name, ref="main")),
            ("code", (638, 480, 180, 100), dict(path=str(outside))),
        )
        sources = [replay.create(kind, rect, **props) for kind, rect, props in source_specs]
        other_root = box.scratch / "M9 transfer"
        other_root.mkdir()
        other = rpc(endpoint, "board.open", root=str(other_root))["board"]
        replay.wire = AttentionWire(box.home / "tabs.sock", endpoint).start(box, stack)
        launch("m9-viewer-clipboard")
        replay.clipboard_props(sources, other)
        replay.window.quit()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("viewer", "easld", "zmx", "out"):
        parser.add_argument(f"--{flag}", required=True, type=Path)
    parser.set_defaults(scratch_parent=Path("/tmp"), terminal=False, terminal_regressions=False,
                        notes_only=False, changes_only=False, browser_only=False, html_video=False)
    args = parser.parse_args()
    for flag in ("viewer", "easld", "zmx", "out"):
        if not getattr(args, flag).is_absolute():
            parser.error(f"--{flag} must be an absolute path")
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)), "M9 behavior on private X11",
               dict(ok=False, frames={}, cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
