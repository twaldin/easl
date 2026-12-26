#!/usr/bin/env python3
"""Replay M7 canvas shortcuts on private Xvfb, easld and zmx. Requires xclip."""

import argparse
from contextlib import ExitStack
import os
from pathlib import Path
import shlex
import signal
import sys
import time

from PIL import Image, ImageChops

sys.dont_write_bytecode = True

from prove_attention_x11 import AttentionWire
from prove_m6_x11 import screen_rect, selection_at
from prove_x11 import (
    COLORS, DOCK_INSET, MENU_COMMANDS, PerfBoard, SIGNALS, TERMINAL_PROMPT, TILE_HEADER, Window, bright_pixels, canvas_outline,
    changes_git, dock_span, frame, go_to_state, identical, interrupts, isolate, lengthen, match, owned_terminal_board,
    owned_terminal_pid, quiet, record, require, rpc, runs, setup_scope, sha256, software_display, tab_chips,
    terminal_glyphs, until, prompt_dock_top, walkthrough_stop_pixels,
)


MARKDOWN = "# West ledger\n\n- **Alpha**\n- `beta`\n"
HIDE = "ctrl+alt+y"
LEAVE = "ctrl+shift+Escape"
TRAY_WRITES = {"tray.stage", "tray.unstage", "tray.drain", "tray.commit"}
# Each menu in the footer: its place, how many of its commands fit over the footer at once, and the row of each command.
MENU = {name: (index, min(len(MENU_COMMANDS[name]), 23), {label: row for row, label in enumerate(MENU_COMMANDS[name])})
        for index, name in enumerate(("Easl", "File", "Edit", "View", "Board"))}


def fixtures(box):
    root = box.cwd
    tracked = root / "review.txt"
    tracked.write_text("First line\nBefore M7\nLast line\n", encoding="utf-8")
    changes_git(box, root, "init", "-q")
    changes_git(box, root, "add", "review.txt")
    changes_git(box, root, "commit", "-qm", "Review fixture")
    tracked.write_text("First line\nAfter M7\nLast line\n", encoding="utf-8")
    with (root / "oversize.txt").open("wb") as file:
        file.truncate((1 << 20) + 1)
    received = box.scratch / "pty-input"
    received.touch()
    reader = box.scratch / "raw-pty.py"
    reader.write_text('''import os
import sys
import tty

tty.setraw(0)
os.write(1, b"\\033[?2004h\\033[?25l\\033[48;2;38;86;62m\\033[38;2;255;230;0mEASL READY\\033[0m\\r\\n")
with open(sys.argv[1], "ab", buffering=0) as log:
    while data := os.read(0, 65536):
        log.write(data)
''', encoding="utf-8")
    return reader, received


def journey(box, viewer, easld, receipt, save, *, zmx):
    receipt["executables"] = {name: sha256(path) for name, path in
                              (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    bin_dir = box.home / ".local/bin"
    bin_dir.mkdir(parents=True)
    (bin_dir / "zmx").symlink_to(zmx)
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, board, namespace, sessions = host
        reader, received = fixtures(box)
        with (box.home / "terminal.rc").open("a", encoding="utf-8") as rc:
            rc.write("exec " + shlex.join([sys.executable, str(reader), str(received)]) + "\n")
        display, env = software_display(box, stack)
        env = dict(env, PATH=f"{bin_dir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace))
        wire = AttentionWire(box.home / "viewer.sock", endpoint).start(box, stack)
        replay = Replay(box, endpoint, board, wire, receipt, save)
        replay.seed_canvas()
        proc, _ = stack.enter_context(box.child("m7-viewer", viewer, "--socket", wire.path,
                                                "--board", board, "--no-recent", env=env))
        replay.window = Window(box, display, proc)
        replay.groups()
        replay.prompt_and_tray()
        terminal = replay.typing_menu(received, sessions)
        replay.paste_mentions(terminal, received)
        replay.clipboard(terminal, sessions)
        replay.code_refusals()
        replay.review_changes()
        replay.window.quit()


class Replay:
    def __init__(self, box, host, board, wire, receipt, save):
        self.box, self.host, self.board, self.wire = box, host, board, wire
        self.receipt, self.save = receipt, save

    def call(self, method, **params):
        return rpc(self.host, method, board=self.board, **params)

    def objects(self):
        return {o["id"]: o for o in self.call("board.get")["objects"]}

    def create(self, kind, rect, **props):
        props, scope = setup_scope(kind, props)
        return self.call("object.create", type=kind, overlap="allow", frame=dict(zip("xywh", rect)), props=props,
                         **scope)["object"]["id"]

    def seed_canvas(self):
        self.west = self.create("note", (80, 65, 185, 105), title="West ledger", markdown=MARKDOWN)
        self.cover = self.create("note", (340, 105, 170, 100), title="Cover note", markdown="Cover text")
        self.direct = self.create("note", (550, 75, 180, 100), title="Direct member", markdown="Outer context")
        leaf = self.create("note", (585, 255, 165, 96), title="Nested member", markdown="Inner context")
        self.inner = self.create("group", (550, 210, 220, 170), title="Inner region", members=[leaf])
        self.outer = self.create("group", (515, 25, 255, 365), title="Outer region", members=[self.direct, self.inner])
        self.notes = {self.west, self.cover, self.direct, leaf}
        self.initial = self.objects()

    def wait(self, label, check):
        try:
            return until(label, self.window.process, check)
        except AssertionError:
            if self.window.process.poll() is None:
                self.window.capture().save(self.box.out / "failed-wait.png")
            raise

    def press(self, *keys):
        self.window.xdo("key", "--delay", 45, *keys)

    def type(self, text):
        self.window.xdo("type", "--clearmodifiers", text)

    def click(self, x, y):
        self.window.xdo("mousemove", "--window", self.window.id, round(x), round(y), "click", 1)

    def rect(self, id):
        return screen_rect(self.initial[id], self.camera)

    def click_tile(self, id, *, header=False):
        x, y, w, h = self.rect(id)
        self.click(x + w / 2, y + (12 if header else h * .65))

    def marquee(self, *ids):
        rects = [self.rect(id) for id in ids]
        a = min(x for x, _, _, _ in rects) - 9, min(y for _, y, _, _ in rects) - 9
        b = max(x + w for x, _, w, _ in rects) + 9, max(y + h for _, y, _, h in rects) + 9
        move = ("mousemove", "--window", self.window.id)
        self.window.xdo(*move, *a, "mousedown", 1, "sleep", ".08", *move, *b, "sleep", ".08", "mouseup", 1)

    def shot(self, label, check=lambda _: {}):
        try:
            image = frame(self.window, self.receipt, label, check, time.monotonic())
        except AssertionError:
            if self.window.process.poll() is None:
                self.window.capture().save(self.box.out / f"failed-{label}.png")
            raise
        self.save()
        return image

    def view(self, image):
        return self.dock(image)[1]

    def dock(self, image):
        """The Prompt, whose size the chrome text's has, which the footer's height tells."""
        win = self.window
        scale = min((100, 115, 130, 150), key=lambda scale: abs(win.height - win.canvas_height - 44 * scale / 100))
        left, right = dock_span(image.width, scale)
        return left, prompt_dock_top(image, win.canvas_height, scale=scale), right, win.canvas_height - DOCK_INSET

    def in_dock(self, image):
        """The Prompt without its edge, which OCR reads no text in."""
        left, top, right, bottom = self.dock(image)
        return left + 2, top + 2, right - 2, bottom - 2

    def footer(self, image):
        y = self.window.canvas_height
        # Right of the menus.
        return image.crop((368, y + 24, self.window.width - 8, self.window.height - 1))

    def notice(self, label, action):
        baseline = self.footer(self.window.capture())
        action()

        def check(image):
            require(not identical(self.footer(image), baseline), "no new footer notice")
            return {}

        self.shot(label, check)

    def menu(self, name, action, label=None):
        index, count, row = MENU[name]
        win = self.window
        left = 8 + 44 * index
        self.click(left + 22, win.height - 10)

        def rows(image):
            bottom = win.canvas_height - 5
            top = bottom - 8
            require(match(image.getpixel((left + 3, top)), "floating"), f"{name} menu is closed")
            while top > 0 and match(image.getpixel((left + 3, top - 1)), "floating"):
                top -= 1
            bands = []
            for y in range(top, bottom):
                if bright_pixels(image, (left + 12, y, left + 170, y + 1)) >= 3:
                    if not bands or y - bands[-1][1] > 4:
                        bands.append([y, y])
                    else:
                        bands[-1][1] = y
            found = [(a + b) // 2 for a, b in bands]
            require(len(found) == count, f"expected {count} commands in {name}, found {found}")
            return dict(rows=found, command=action)

        if name == "View":
            self.wait("View menu opened", lambda: rows(win.capture()))
            win.xdo("mousemove", "--window", win.id, left + 50, win.canvas_height - 20,
                    "click", "--repeat", 8, 5)
            quiet(win.process)

        if label:
            self.shot(label, rows)
            opened = self.receipt["frames"][label]
        else:
            opened = self.wait(f"{name} menu", lambda: rows(win.capture()))
        # View is at its end by now.
        self.click(left + 50, opened["rows"][row[action] - (len(row) if name == "View" else 0)])

    def clip(self):
        result = self.box.run("xclip", "-selection", "clipboard", "-target", "UTF8_STRING", "-out", env=self.window.env)
        require(result.returncode == 0, f"xclip could not read the private clipboard: {result.stderr!r}")
        return result.stdout.decode("utf-8")

    def expect_text(self, text):
        def check():
            got = self.clip()
            require(got == text, f"expected clipboard {text!r}, got {got!r}")
        self.wait("system clipboard text", check)

    def expect_ids(self, ids):
        self.menu("Board", "Copy Object ID")

        def check():
            got = self.clip().splitlines()
            require(len(got) == len(ids) and set(got) == set(ids), f"expected selected IDs {ids}, got {got}")
            return got

        return self.wait("system clipboard IDs", check)

    def requests(self, start, methods):
        return [(c, p) for c, k, p in self.wire.records()[start:]
                if k == "request" and p["method"] in methods]

    def exchange(self, start, method):
        requests = self.requests(start, {method})
        require(len(requests) == 1, f"expected one {method}, got {requests}")
        connection, request = requests[0]
        responses = [p for c, k, p in self.wire.records()[start:]
                     if c == connection and k == "reply" and p["id"] == request["id"]]
        require(len(responses) == 1, f"missing single reply to {method}: {responses}")
        return request["params"], responses[0]

    def outline(self, image):
        return canvas_outline(image, self.window.width, self.view(image))

    def selected(self, image):
        rect = self.outline(image)
        require(rect is not None, "canvas has no selected outline")
        return dict(bounds=rect)

    def groups(self):
        win = self.window
        before = self.call("board.get")
        home = PerfBoard(self.initial.values()).fit(win)
        self.camera = home
        self.shot("01-board-ready", lambda im: dict(dock_top=self.view(im)))
        self.menu("Edit", "Select All")
        self.shot("02-board-select-all", self.selected)
        whole = self.expect_ids(self.notes)
        self.click_tile(self.outer, header=True)
        parent = self.expect_ids({self.outer})
        self.menu("Board", "Enter Group")
        self.press("ctrl+a")
        self.shot("03-entered-select-all", self.selected)
        active = self.expect_ids({self.direct})
        left, top, right, _ = self.receipt["frames"]["03-entered-select-all"]["bounds"]
        obj = self.initial[self.direct]["frame"]
        zoom = (right - left) / obj["w"]
        self.camera = zoom, left - obj["x"] * zoom, top - obj["y"] * zoom
        self.click_tile(self.inner, header=True)
        nested = self.expect_ids({self.inner})
        self.click_tile(self.direct)
        clicked = self.expect_ids({self.direct})
        self.marquee(self.outer)
        self.shot("04-entered-marquee", self.selected)
        enclosed = self.expect_ids({self.direct, self.inner})
        self.menu("View", "Exit Group")
        self.press("ctrl+a")
        self.expect_ids(self.notes)
        self.press("Home")
        self.camera = home
        self.click_tile(self.outer, header=True)
        self.menu("Board", "Enter Group")
        self.press("ctrl+a", HIDE, "ctrl+o")

        def chrome(image, *, hidden, modal):
            if modal:
                require(go_to_state(win, image) is not None, "Code picker did not open")
            else:
                require(match(image.getpixel((win.width // 2 - 185, 67)), "background"),
                        "Code picker still covers the board")
            tabs = len(list(tab_chips(win, image)))
            require(bool(tabs) != hidden, f"wrong chrome: {tabs} tabs")
            return dict(tabs=tabs, modal=modal)

        self.shot("05-code-picker-over-hidden-group", lambda im: chrome(im, hidden=True, modal=True))
        self.press("Escape")
        self.shot("06-escape-dismisses-modal-first", lambda im: chrome(im, hidden=True, modal=False))
        self.press("Escape")
        self.shot("07-escape-restores-chrome-second", lambda im: dict(chrome(im, hidden=False, modal=False), **self.selected(im)))
        self.press("ctrl+a")
        self.expect_ids({self.direct})
        self.press("Escape")
        self.shot("08-escape-exits-group-with-selection", self.selected)
        self.press("Escape")
        self.shot("09-escape-clears-selection-last", self.deselected)
        self.press("ctrl+a")
        self.expect_ids(self.notes)
        self.press("Home")
        require(self.call("board.get") == before, "selection or group navigation changed the board")
        self.receipt["selection"] = dict(board=whole, parent=parent, inside=active, nested=nested,
                                         clicked=clicked, marquee=enclosed)
        self.save()

    def deselected(self, image):
        require(self.outline(image) is None, "Escape after exiting the group did not clear selection")
        return dict(dock_top=self.view(image))

    def chips(self, image, count):
        # Above the Prompt's own line, each row of them starts without text.
        bounds, top = [], self.view(image)
        for y in range(top + 1, self.window.canvas_height - 53):
            row = runs((image.getpixel((x, y)) for x in range(165, 795)), lambda rgb: match(rgb, "raised"), 45)
            # The text in a row breaks it, but the next one is lower by more than its height.
            if row and (not bounds or y - top - bounds[-1][2] >= 20):
                bounds += [(165 + left, 165 + right, y - top) for left, right in row]
        require(len(bounds) == count, f"expected {count} staged chips, got {bounds}")
        return dict(chips=bounds)

    def prompt_and_tray(self):
        self.click_tile(self.west)
        self.menu("Edit", "Copy Note as Markdown")
        self.expect_text(MARKDOWN)
        self.menu("Edit", "Write Prompt")
        self.type("draft stays in Prompt")
        self.press("ctrl+a", "ctrl+c")
        self.expect_text("draft stays in Prompt")
        self.shot("10-prompt-focused-selection-kept", lambda im: self.note_selected(im, self.west))
        self.press("BackSpace", "Escape")
        single = self.expect_ids({self.west})
        self.marquee(self.west, self.cover)
        pair = {self.west, self.cover}
        self.expect_ids(pair)
        start = len(self.wire.records())
        self.menu("Edit", "Mention")
        self.shot("11-staged-two-mentions", lambda im: self.chips(im, 2))
        staged = self.receipt["frames"]["11-staged-two-mentions"]["chips"]
        self.press("ctrl+shift+m")
        quiet(self.window.process)
        require(self.chips(self.window.capture(), 2)["chips"] == staged, "repeated Mention changed the chips")
        self.press("ctrl+alt+shift+m")
        self.shot("11a-removed-last-mention", lambda im: self.chips(im, 1))
        left = self.receipt["frames"]["11a-removed-last-mention"]["chips"]
        require(left == staged[:1], "Remove Last Mention did not keep the first chip")
        self.notice("12-paste-mentions-no-terminal", lambda: self.menu("Edit", "Paste Mentions into Terminal"))
        quiet(self.window.process)
        require(self.chips(self.window.capture(), 1)["chips"] == left, "no-target paste consumed a mention")
        self.press("ctrl+shift+m")
        self.wait("restaged missing chip", lambda: self.chips(self.window.capture(), 2))
        self.menu("Edit", "Clear Mentions")
        self.shot("12a-cleared-mentions", lambda im: self.chips(im, 0))
        require(not self.requests(start, TRAY_WRITES) and not self.call("tray.list")["mentions"],
                "private chips changed the shared host tray")
        self.receipt["prompt_and_tray"] = dict(markdown=MARKDOWN, restored_selection=single,
                                                staged_bounds=staged, after_pop=left, after_clear=[])
        self.save()

    def note_selected(self, image, id):
        rect = self.rect(id)
        require(selection_at(image, rect), f"selection border missing for {id}")
        return dict(selected=id, rect=rect)

    def typing_menu(self, received, sessions):
        win = self.window
        terminal = self.create("terminal", (220, 90, 270, 250), title="M7 private PTY")
        z = self.objects()[terminal]["z"]
        self.call("object.update", id=self.cover, z=z + 5)
        self.initial = self.objects()
        self.camera = PerfBoard(self.initial.values()).fit(win)
        self.wait("owned viewer attachment", lambda: owned_terminal_pid(sessions(), self.box.home, self.board, terminal, 1))
        self.press("Home")
        x, y, w, h = self.rect(terminal)
        term_crop = (x + 2, y + TILE_HEADER, x + w - 2, y + h - 2)
        self.shot("13-private-terminal-ready", lambda im: dict(ink=terminal_glyphs(im, term_crop, TERMINAL_PROMPT).histogram()[255]))
        self.click_tile(terminal)
        self.type("before-menu")

        def read_ends(suffix):
            data = received.read_bytes()
            require(data.endswith(suffix), f"private PTY did not take {suffix!r}: {data!r}")
            return data

        self.wait("selected terminal typing", lambda: read_ends(b"before-menu"))
        start = len(self.wire.records())
        self.press("ctrl+shift+bracketright", "ctrl+a")
        self.type("after-chords")
        keys = self.wait("terminal kept Ctrl+A and subsequent typing", lambda: read_ends(b"\x01after-chords"))
        before = self.objects()
        require(before[terminal]["z"] < before[self.cover]["z"], "keyboard Bring to Front reordered a typing terminal")
        require(not self.requests(start, {"object.update", "object.batch", "layout.stack"}), "typing chord wrote a layer")
        cx, cy, cw, _ = self.rect(self.cover)
        overlap = (cx + cw - 40, cy + 15)
        self.shot("14-typing-chord-keeps-terminal-behind", lambda im: self.overlap(im, overlap, "header"))
        self.menu("Board", "Bring to Front", "15-board-menu-while-typing")

        def raised():
            after = self.objects()
            require(after[terminal]["z"] > after[self.cover]["z"], "menu did not raise the typing terminal")
            require(after[terminal]["frame"] == before[terminal]["frame"], "stacking moved the terminal frame")
            return {id: after[id]["z"] for id in (terminal, self.cover)}

        layers = self.wait("menu raises typing terminal", raised)
        self.type("after-menu")
        data = self.wait("menu kept the same typing recipient", lambda: read_ends(b"after-menu"))
        require(data == keys + b"after-menu", "menu inserted additional PTY input")
        self.shot("16-menu-raised-typing-terminal", lambda im: self.overlap(im, overlap, "header", present=False))
        self.receipt["typing_menu"] = dict(before={id: before[id]["z"] for id in layers}, after=layers,
                                           pty=data.decode("ascii"))
        self.save()
        return terminal

    def overlap(self, image, point, color, *, present=True):
        pixel = image.getpixel(point)
        require(match(pixel, color) == present, f"unexpected overlap pixel at {point}: {pixel}")
        return dict(point=point, rgb=pixel)

    def paste_mentions(self, terminal, received):
        self.press(LEAVE)
        start = len(self.wire.records())
        before = received.read_bytes()
        self.notice("17-paste-mentions-empty", lambda: self.menu("Edit", "Paste Mentions into Terminal"))
        quiet(self.window.process)
        require(received.read_bytes() == before and not self.requests(start, TRAY_WRITES),
                "empty paste changed private PTY input or used the host tray")
        self.click_tile(self.direct)
        self.menu("Edit", "Mention")
        self.wait("one ready mention", lambda: self.chips(self.window.capture(), 1))
        self.click_tile(terminal)
        before = received.read_bytes()
        start = len(self.wire.records())
        self.menu("Edit", "Paste Mentions into Terminal")
        note = self.call("object.get", id=self.direct)["object"]["props"]
        text = (f'<canvas-mentions board="{self.board}" root="{self.box.cwd}">\n'
                f'[1] note {self.direct} "{note["title"]}"\n'
                f'    {note["markdown"]}\n'
                'Read more with the easl SDK or CLI: easl get <id> --as graph; look with easl render <id>\n'
                '</canvas-mentions>\n')
        expected = b"\x1b[200~" + text.replace("\n", "\r").encode() + b"\x1b[201~"
        self.wait("one bracketed paste reached the private PTY", lambda: require(
            received.read_bytes() == before + expected, f"wrong PTY paste: {received.read_bytes()[len(before):]!r}"))
        quiet(self.window.process)
        require(received.read_bytes() == before + expected, "an Enter or extra bytes followed the paste")
        require(not self.requests(start, TRAY_WRITES | {"agent.prompt"}) and not self.call("tray.list")["mentions"],
                "private paste sent a prompt or changed the shared host tray")
        self.receipt["paste_mentions"] = dict(target=terminal, host_context=self.box.normalize(text),
                                              pty_bytes=expected.hex(), after=[])
        self.shot("18-paste-mentions-consumed", lambda im: self.chips(im, 0))
        self.press(LEAVE)

    def clipboard(self, terminal, sessions):
        before = self.objects()
        self.press("ctrl+a")
        ids = self.expect_ids(self.notes | {terminal})
        self.notice("19-copy-skips-terminal", lambda: self.press("ctrl+c"))
        start = len(self.wire.records())
        self.menu("Edit", "Paste")

        def copies():
            now = self.objects()
            require(before.items() <= now.items(), "paste changed or removed an original")
            new = {id: now[id] for id in now.keys() - before.keys()}
            require(len(new) == len(self.notes), f"expected {len(self.notes)} pasted notes, got {new}")
            by_title = {o["props"]["title"]: o for o in new.values()}
            offsets = set()
            for id in self.notes:
                original = before[id]
                title = original["props"]["title"]
                require(title in by_title, f"missing copy of {title!r}")
                duplicate = by_title[title]
                require(duplicate["type"] == "note" and duplicate["props"] == original["props"], "paste changed note contents")
                a, b = original["frame"], duplicate["frame"]
                require((a["w"], a["h"]) == (b["w"], b["h"]), "paste resized a note")
                offsets.add(tuple(round(b[k] - a[k], 3) for k in "xy"))
            require(len(offsets) == 1 and all(v > 0 for v in next(iter(offsets))), f"paste did not offset the selection: {offsets}")
            return new, next(iter(offsets))

        pasted, offset = self.wait("paste made only offset notes", copies)
        writes = self.requests(start, {"object.batch", "object.create", "object.update", "object.upsert", "object.delete"})
        require(len(writes) == 1 and writes[0][1]["method"] == "object.batch", f"paste was not one host batch: {writes}")
        ops = writes[0][1]["params"]["ops"]
        require(len(ops) == len(pasted) and all(op["method"] == "object.create" for op in ops), f"unexpected paste ops: {ops}")
        selected = self.expect_ids(pasted.keys())
        self.shot("20-pasted-selection", self.selected)
        start = len(self.wire.records())
        self.press("ctrl+z")
        self.wait("one Undo removed the whole paste", lambda: require(self.objects() == before, "paste partly survived Undo"))
        self.shot("21-paste-undone", lambda im: dict(dock_top=self.view(im)))
        self.press("ctrl+shift+z")
        redone, _ = self.wait("one Redo restored the whole paste", copies)
        require(redone.keys() == pasted.keys(), "Redo changed copied IDs")
        require([p["method"] for _, p in self.requests(start, {"board.undo", "board.redo"})] == ["board.undo", "board.redo"],
                "paste did not replay in single Undo and Redo steps")
        require(set(sessions()) == {f"canvas-{terminal}"}, "clipboard duplicated or removed the live PTY")
        self.shot("22-paste-redone", lambda im: dict(dock_top=self.view(im)))
        self.receipt["clipboard"] = dict(original_ids=ids, pasted_ids=selected, offset=offset, batch_ops=ops,
                                         undo_steps=1, redo_steps=1)
        self.save()
        self.press("ctrl+z", "Escape")
        self.wait("restored canvas before File actions", lambda: require(self.objects() == before, "paste remained on the board"))

    def code_refusals(self):
        baseline = self.objects()
        details = {}
        for label, query, code, text, min_width in (
            ("23-code-not-found", "missing.txt:1", "not_found", "code source not found", 70),
            ("24-code-unreadable", "oversize.txt:1", "unreadable", "code source exceeds the 1 MiB range limit", 180),
        ):
            self.press("ctrl+o")
            self.type(query)
            start = len(self.wire.records())
            self.press("Return")
            params, reply = self.wait(query, lambda: self.exchange(start, "code.validate_location"))
            require(Path(params["path"]).name == query.split(":")[0] and params.get("line") == 1,
                    f"Code sent the wrong location: {params}")
            require(reply.get("ok") is False and reply["error"]["code"] == code and reply["error"]["message"] == text,
                    f"{query} did not get its own refusal: {reply}")

            def refused(image):
                state = go_to_state(self.window, image)
                require(state and len(state["rows"]) == 1 and state["says"], f"Code picker lost the rejected row: {state}")
                left, _, right, bottom = state["panel"]
                detail = image.crop((left + 12, bottom - 28, right - 12, bottom - 6))
                diff = ImageChops.difference(detail, Image.new("RGB", detail.size, COLORS["floating"]))
                ink = diff.convert("L").point(lambda value: 255 if value > 35 else 0).getbbox()
                require(ink and ink[2] - ink[0] >= min_width, f"Code detail is still generic or missing: {ink}")
                return dict(picker=state, host_code=code, host_message=text, detail_width=ink[2] - ink[0])

            self.shot(label, refused)
            require(not self.requests(start, {"object.create", "object.batch"}) and self.objects() == baseline,
                    "refused Code picker wrote a tile")
            details[query] = reply["error"]
            self.press("Escape")
        self.receipt["code_refusals"] = details
        self.save()

    def review_changes(self):
        win = self.window
        lengthen(win, 440)
        self.shot("25-short-viewport-before-review", lambda im: dict(dock_top=self.view(im), height=win.height))
        self.press("ctrl+shift+r")

        def change():
            tiles = [o for o in self.objects().values() if o["type"] == "changes"]
            require(len(tiles) == 1 and tiles[0]["props"].get("base", "HEAD") == "HEAD", "did not create the working-tree Changes tile")
            return tiles[0]

        tile = self.wait("created working-tree Changes", change)

        def framed(image):
            dock = self.view(image)
            bounds = self.outline(image)
            require(bounds is not None, "no Changes selection above the Prompt dock")
            left, top, right, bottom = bounds
            w, h = right - left, bottom - top
            world = tile["frame"]
            require(w > 250 and abs(h - w * world["h"] / world["w"]) <= 5, f"Changes is clipped or not framed: {bounds}")
            require(bottom + 8 <= dock, f"Changes runs into the Prompt dock: {bounds}, dock y={dock}")
            result = walkthrough_stop_pixels(image, (left, top, w, h), dock)
            for color in ("diff_added", "diff_removed"):
                require(any(match(image.getpixel((right - 18, y)), color) for y in range(top + 32, bottom - 4)),
                        f"Changes shows no working-tree {color} row")
            return dict(result, tile=tile["id"], viewport_height=win.height, bottom=bottom)

        self.shot("26-changes-created-above-prompt", framed)
        before = self.objects()
        original = self.receipt["frames"]["26-changes-created-above-prompt"]["stop_rect"]
        win.drag((240, 28), (900, 28))

        def displaced(image):
            outline = self.outline(image)
            require(outline is None or outline[0] > original[0] + 200, "pan did not displace Changes before reuse")
            return dict(outline=outline)

        self.shot("26a-changes-panned-away", displaced)
        self.press("ctrl+shift+r")
        self.shot("27-changes-reused-above-prompt", framed)
        require(self.objects() == before, "repeat Review Changes wrote a new tile")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("viewer", "easld", "zmx", "out"):
        parser.add_argument(f"--{flag}", required=True, type=Path)
    parser.set_defaults(scratch_parent=Path("/tmp"), terminal=False, terminal_regressions=False,
                        notes_only=False, changes_only=False, browser_only=False)
    args = parser.parse_args()
    for flag in ("viewer", "easld", "zmx", "out"):
        if not getattr(args, flag).is_absolute():
            parser.error(f"--{flag} must be an absolute path")
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)),
               "M7 canvas shortcuts on private X11", dict(ok=False, frames={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
