#!/usr/bin/env python3
"""Replay M8 on private Xvfb, easld and zmx. Requires xclip, English tesseract and the M7 replay dependencies."""

import argparse
from contextlib import ExitStack
from io import BytesIO
import json
import os
from pathlib import Path
import shlex
import signal
import subprocess
import sys
import time

from PIL import Image, ImageOps

sys.dont_write_bytecode = True

import prove_m7_x11 as m7
from prove_attention_x11 import AttentionWire
from prove_x11 import (
    PerfBoard, SIGNALS, TERMINAL_PROMPT, TILE_HEADER, Window, canvas_outline, identical, interrupts,
    isolate, match, owned_terminal_board, owned_terminal_pid, quiet, record, reply_to, require,
    scrimmed, sha256, software_display, switcher_state, terminal_damage, terminal_glyphs, view_menu_rows,
)


EDIT = m7.MENU["Edit"][2] | dict(zip((
    "Duplicate Selection", "Align Left", "Align Center", "Align Right", "Align Top", "Align Middle",
    "Align Bottom", "Distribute Horizontally", "Distribute Vertically",
), range(13, 22)))
ZOOM_ID = "toggleBoardZoomPast100"
ZOOM_LABEL = "Allow Board Zoom Past 100%"
PASTE = "Paste Mentions into Terminal"
OPEN, CLOSE = b"\x1b[200~", b"\x1b[201~"
MODE_OFF = (82, 55, 69)
WRITES = {"object.create", "object.update", "object.batch", "object.delete", "layout.translate"}


def object_op(kind, rect=None, **props):
    params = dict(type=kind, props=props, overlap="allow")
    if rect is not None:
        params["frame"] = dict(zip("xywh", rect))
    return dict(method="object.create", params=params)


def visible_state(objects):
    return {id: {k: o.get(k) for k in ("type", "frame", "props", "parent", "z")}
            for id, o in objects.items()}


def private_reader(box):
    received, mode = box.scratch / "pty-input", box.scratch / "paste-mode"
    received.touch()
    mode.write_text("h", encoding="ascii")
    reader = box.scratch / "raw-pty.py"
    reader.write_text('''import os
from pathlib import Path
import select
import sys
import tty

tty.setraw(0)
mode = Path(sys.argv[2])
previous = None
with open(sys.argv[1], "ab", buffering=0) as log:
    while True:
        command = mode.read_bytes()
        if command in (b"h", b"l") and command != previous:
            color = b"38;86;62" if command == b"h" else b"82;55;69"
            label = b"PASTE ENABLED" if command == b"h" else b"PASTE DISABLED"
            os.write(1, b"\\033[?2004" + command + b"\\033[?25l\\033[2J\\033[H\\033[48;2;" + color
                     + b"m\\033[38;2;255;230;0m" + label + b"\\033[0m\\r\\n")
            previous = command
        if select.select([0], [], [], 0.02)[0]:
            data = os.read(0, 65536)
            if not data:
                break
            log.write(data)
''', encoding="utf-8")
    with (box.home / "terminal.rc").open("a", encoding="utf-8") as rc:
        rc.write("exec " + shlex.join([sys.executable, str(reader), str(received), str(mode)]) + "\n")
    return received, mode


class Replay(m7.Replay):
    def evidence(self, name, **observed):
        self.receipt["cases"][name] = observed
        self.save()

    def home(self):
        snapshot = self.call("board.get")
        revision = f"revision={snapshot['revision']} "
        self.wait("viewer read the current host revision", lambda: require(
            any(revision in line for line in reversed(self.log.read_text().splitlines())
                if line.startswith("board.get loaded ")), f"no board.get with {revision.rstrip()}"))
        self.initial = {o["id"]: o for o in snapshot["objects"]}
        self.camera = PerfBoard(self.initial.values()).fit(self.window)
        self.press("Home")
        quiet(self.window.process)

    def set_clip(self, text):
        subprocess.run(("xclip", "-selection", "clipboard", "-in"), input=text.encode(), env=self.window.env,
                       cwd=self.box.cwd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=4, check=True)
        self.expect_text(text)

    def copied_notes(self, count, *, questions=0, terminals=0):
        def check():
            header, _, body = self.clip().partition("\n")
            require(header == "easl-canvas:1", "canvas copy has not published")
            payload = json.loads(body)
            require([obj["type"] for obj in payload["objects"]] == ["note"] * count
                    and payload.get("questions", 0) == questions and payload.get("terminals", 0) == terminals,
                    f"canvas copy did not contain the expected notes and skipped counts: {payload}")
            return payload

        return self.wait("canvas copy was published", check)

    def ids(self, wanted):
        self.set_clip("Unchanged clipboard fixture")
        return self.expect_ids(wanted)

    def pick(self, *ids, header=False):
        self.click_tile(ids[0], header=header)
        for id in ids[1:]:
            x, y, w, h = self.rect(id)
            self.window.xdo("mousemove", "--window", self.window.id, round(x + w / 2),
                            round(y + (12 if header else h * .65)), "keydown", "Shift_L", "click", 1,
                            "keyup", "Shift_L")

    def menu(self, name, action, label=None):
        if name != "Edit":
            return super().menu(name, action, label)
        win = self.window
        left = 100
        self.click(left + 22, win.height - 10)

        def row(image):
            bottom = win.canvas_height - 5
            top = bottom - 4
            require(match(image.getpixel((left + 3, top)), "panel"), "Edit menu is closed")
            while top and match(image.getpixel((left + 3, top - 1)), "panel"):
                top -= 1
            bands = []
            for y in range(top, bottom):
                if sum(min(image.getpixel((x, y))) >= 65 for x in range(left + 12, left + 170)) >= 3:
                    if not bands or y - bands[-1][1] > 4:
                        bands.append([y, y])
                    else:
                        bands[-1][1] = y
            require(len(bands) == 22, f"Edit menu did not show all 22 rows: {bands}")
            start, end = bands[EDIT[action]]
            ink = max(min(rgb) for rgb in image.crop((left + 12, start, left + 230, end + 1)).getdata())
            return dict(row=(start + end) // 2, command=action, label_ink=ink)

        if label:
            self.shot(label, row)
            hit = self.receipt["frames"][label]
        else:
            hit = self.wait(f"Edit menu for {action}", lambda: row(win.capture()))
        self.click(left + 50, hit["row"])
        return hit

    def state_is(self, expected, label):
        return self.wait(label, lambda: require(visible_state(self.objects()) == expected, label))

    def round_trip(self, label, before, after):
        start = len(self.wire.records())
        quiet(self.window.process)
        self.press("ctrl+z")
        self.state_is(before, f"{label}: one Undo restores the prior state")
        self.wait(f"{label}: viewer settled Undo", lambda: self.footer_says(self.window.capture(), "Undone."))
        self.press("ctrl+shift+z")
        self.state_is(after, f"{label}: one Redo restores all changes")
        self.wait(f"{label}: viewer settled Redo", lambda: self.footer_says(self.window.capture(), "Redone."))
        methods = [p["method"] for _, p in self.requests(start, {"board.undo", "board.redo"})]
        require(methods == ["board.undo", "board.redo"], f"{label}: wrong replay requests: {methods}")
        self.press("ctrl+z")
        self.state_is(before, f"{label}: restore fixture")
        self.wait(f"{label}: viewer settled final Undo", lambda: self.footer_says(self.window.capture(), "Undone."))
        return methods

    def copies(self, before, sources):
        def check():
            now = visible_state(self.objects())
            require(before.items() <= now.items(), "paste or duplicate changed the originals")
            new = {id: o for id, o in now.items() if id not in before}
            by_title = {o["props"].get("title"): o for o in new.values()}
            require(len(new) == len(sources), f"wanted copies of {sources}, found {new}")
            offsets = set()
            for id in sources:
                original = before[id]
                copy = by_title.get(original["props"]["title"])
                require(copy and copy["type"] == original["type"] and copy["props"] == original["props"],
                        f"copy changed the contents of {id}: {copy}")
                a, b = original["frame"], copy["frame"]
                require((a["w"], a["h"]) == (b["w"], b["h"]), f"copy resized {id}")
                offsets.add(tuple(round(b[k] - a[k], 4) for k in "xy"))
            require(len(offsets) == 1, f"copy moved tiles independently: {offsets}")
            return now, new, offsets.pop()
        return self.wait("whole selection arrived at the host", check)

    def footer_says(self, image, expected):
        strip = ImageOps.invert(self.footer(image).convert("L"))
        strip = ImageOps.expand(strip.resize((strip.width * 4, strip.height * 4)), border=16, fill=245)
        with BytesIO() as png:
            strip.save(png, format="PNG")
            read = subprocess.run(("tesseract", "stdin", "stdout", "--psm", "7"), input=png.getvalue(),
                                  env=dict(os.environ, OMP_THREAD_LIMIT="1"), capture_output=True, timeout=4, check=True)
        notice = read.stdout.decode().strip()
        punctuation = str.maketrans(",.", "  ")
        require(notice.translate(punctuation).split() == expected.translate(punctuation).split(),
                f"footer: expected {expected!r}, read {notice!r}")
        return dict(notice=notice)

    def did_not_write(self, start, baseline):
        quiet(self.window.process)
        require(self.call("board.get") == baseline, "the supposedly read-only action changed the host board")
        require(not self.requests(start, WRITES), "the supposedly read-only action sent an edit")

    def zoom(self, middle):
        win = self.window
        self.pick(middle, header=True)
        self.ids({middle})
        width = self.initial[middle]["frame"]["w"]

        def bounds(image, factor):
            outline = self.outline(image)
            require(outline is not None and abs(outline[2] - outline[0] - width * factor) <= 4,
                    f"selection should be at {factor:.2f}x: {outline}")
            return dict(outline=outline, zoom_percent=round(factor * 100))

        def zoom_menu(label, close):
            self.click(166, win.height - 10)

            def menu_row(image):
                rows = view_menu_rows(win, image)
                require(len(rows) == 19, f"wrong View menu rows: {rows}")
                return dict(row=rows[7], expected_label=ZOOM_LABEL)

            image = self.shot(label, menu_row)
            row = self.receipt["frames"][label]["row"]
            if close:
                self.press("Escape")
            else:
                self.click(195, row)
            return image.crop((156, row - 6, 395, row + 7))

        self.press("ctrl+0", "ctrl+equal", "ctrl+equal")
        self.shot("zoom-01-default-caps-at-100", lambda im: bounds(im, 1))
        off = zoom_menu("zoom-02-view-label-unchecked", close=False)
        on = zoom_menu("zoom-03-view-label-checked", close=True)
        require(not identical(off, on), "the View toggle did not acquire its checkmark")
        self.press("ctrl+equal")
        self.shot("zoom-04-125-percent", lambda im: bounds(im, 1.25))
        self.press(*(["ctrl+equal"] * 8))
        self.shot("zoom-05-caps-at-400", lambda im: bounds(im, 4))

        with terminal_damage(win, crop=(0, 0, win.width, self.view(win.capture()))) as (_, capture):
            win.xdo("key", "--delay", 0, "ctrl+shift+F8")
            deadline = time.monotonic() + .7
            widths, intermediate = [], None
            while time.monotonic() < deadline:
                image = capture()
                outline = canvas_outline(image, image.width, image.height)
                if outline is None:
                    continue
                pixels = outline[2] - outline[0]
                if width + 5 < pixels < width * 4 - 5 and intermediate is None:
                    intermediate = image
                if not widths or pixels != widths[-1]:
                    widths.append(pixels)
                if abs(pixels - width) <= 3:
                    break
            require(intermediate is not None, f"the shortcut ID must animate through an intermediate zoom: {widths}")
            intermediate.save(self.box.out / "zoom-06-intermediate-clamp.png")
        self.shot("zoom-07-clamped-back-to-100", lambda im: bounds(im, 1))
        self.press("ctrl+equal")
        self.shot("zoom-08-limit-stays-off", lambda im: bounds(im, 1))
        require(identical(off, zoom_menu("zoom-09-unchecked-again", close=True)), "the View toggle stayed checked")
        self.evidence("zoom", action_id=ZOOM_ID, menu_label_capture="zoom-02-view-label-unchecked.png",
                      clamp_outline_widths=widths, rebinding="Ctrl+Shift+F8")

    def arrange(self, notes):
        before = visible_state(self.objects())
        all_frames = {id: before[id]["frame"] for id in notes}
        dimmed = {}
        for command, ids in (("Align Left", notes[:1]), ("Distribute Horizontally", notes[:2])):
            self.pick(*ids)
            self.ids(set(ids))
            baseline, start = self.call("board.get"), len(self.wire.records())
            label = "arrange-disabled-" + command.lower().replace(" ", "-")
            dimmed[command] = self.menu("Edit", command, label)["label_ink"]
            self.press("Escape")
            self.did_not_write(start, baseline)

        cases = (
            ("Align Left", "x", 0, notes[:2]), ("Align Center", "x", .5, notes), ("Align Right", "x", 1, notes),
            ("Align Top", "y", 0, notes), ("Align Middle", "y", .5, notes), ("Align Bottom", "y", 1, notes),
            ("Distribute Horizontally", "x", None, notes), ("Distribute Vertically", "y", None, notes),
        )
        for command, axis, fraction, ids in cases:
            self.home()
            self.pick(*ids)
            self.ids(set(ids))
            size = "w" if axis == "x" else "h"
            frames = {id: all_frames[id] for id in ids}
            ordered = sorted(ids, key=lambda id: frames[id][axis])
            lo, hi = frames[ordered[0]][axis], max(f[axis] + f[size] for f in frames.values())
            if fraction is None:
                gap = (hi - lo - sum(f[size] for f in frames.values())) / (len(frames) - 1)
                positions = {}
                at = lo
                for id in ordered:
                    positions[id] = at
                    at += frames[id][size] + gap
            else:
                anchor = lo + (hi - lo) * fraction
                positions = {id: anchor - f[size] * fraction for id, f in frames.items()}

            label = command.lower().replace(" ", "-")
            enabled = self.menu("Edit", command, f"arrange-menu-{label}")["label_ink"]
            if command in dimmed:
                require(enabled > dimmed[command], f"{command} looked enabled below its selection threshold")

            def moved():
                now = visible_state(self.objects())
                require(now.keys() == before.keys(), f"{command} added or deleted tiles")
                for id, old in before.items():
                    expected = old if id not in positions else dict(old, frame=dict(old["frame"], **{axis: positions[id]}))
                    new = now[id]
                    require(all(new[k] == expected[k] for k in new if k != "frame") and all(
                        abs(new["frame"][k] - expected["frame"][k]) < .01 for k in "xywh"),
                        f"{command}: {id} expected {expected['frame']}, got {new['frame']}")
                require(now != before, f"the {command} fixture was already arranged")
                return now

            after = self.wait(command, moved)
            self.shot(f"arrange-after-{label}", self.selected)
            methods = self.round_trip(command, before, after)
            self.evidence(label, before=frames, after={id: after[id]["frame"] for id in ids}, history=methods)

    def duplicate(self, notes):
        self.home()
        self.pick(*notes)
        self.ids(set(notes))
        sentinel = "Duplicate must leave these clipboard bytes alone"
        self.set_clip(sentinel)
        before = visible_state(self.objects())
        self.press("ctrl+d")
        after, new, offset = self.copies(before, notes)
        require(all(n > 0 for n in offset), f"duplicate on top of its originals: {offset}")
        self.expect_text(sentinel)
        self.shot("duplicate-selected-copies", self.selected)
        methods = self.round_trip("Duplicate Selection", before, after)
        self.expect_text(sentinel)
        self.evidence("duplicate", copied=sorted(new), offset=offset, clipboard=self.clip(), history=methods)

    def absolute_paths(self):
        directory = self.box.cwd / "absolute-fixtures"
        directory.mkdir()
        picture, code = directory / "sky.png", directory / "sample.txt"
        Image.new("RGB", (80, 48), (60, 120, 200)).save(picture)
        code.write_text("A board-owned sample.\n", encoding="utf-8")
        kinds = {
            "image": dict(path=str(picture)),
            "code": dict(path=str(code)),
            "html": dict(html="<p>Board-owned HTML</p>", root=str(directory), allowNetwork=True),
        }
        sources = [self.create(kind, (80 + i * 235, 16, 190, 112), **props)
                   for i, (kind, props) in enumerate(kinds.items())]
        self.home()
        before = visible_state(self.objects())
        self.pick(*sources, header=True)
        self.ids(set(sources))
        self.shot("m1-absolute-path-sources", self.selected)
        cases = {}
        for verb, keys, notice in (
            ("duplicate", ("ctrl+d",), "Duplicated objects."),
            ("paste", ("ctrl+c", "ctrl+v"), "Pasted objects."),
        ):
            start = len(self.wire.records())
            self.press(*keys)
            params, reply = self.wait(f"{verb} batch", lambda: self.exchange(start, "object.batch"))
            require(reply["ok"] and len(params["ops"]) == len(kinds), f"{verb} skipped a host-owned tile: {reply}")

            def copies():
                now = visible_state(self.objects())
                require(before.items() <= now.items(), f"{verb} altered originals")
                new = {id: object for id, object in now.items() if id not in before}
                require(len(new) == len(kinds) and {o["type"] for o in new.values()} == kinds.keys(),
                        f"{verb} did not create all three kinds: {new}")
                for id, obj in new.items():
                    actual = self.call("object.get", id=id)["object"]["props"]
                    expected = kinds[obj["type"]]
                    require(all(actual.get(key) == value for key, value in expected.items()),
                            f"{verb} altered {obj['type']} props: {actual}")
                return new

            self.wait(f"{verb} preserved the host-owned paths", copies)
            self.shot(f"m1-absolute-path-{verb}", lambda im: self.selected(im) | self.footer_says(im, notice))
            cases[verb] = dict(created=len(params["ops"]), path_skips=0, notice=notice)
            self.press("ctrl+z")
            self.state_is(before, f"undo {verb}")
            if verb == "duplicate":
                self.home()
                self.pick(*sources, header=True)
                self.ids(set(sources))
        for id in sources:
            self.call("object.delete", id=id)
        self.evidence("M1", sources=len(sources), **cases)

    def clipboard(self, notes):
        opens = []
        for i, title in enumerate(("Answered fixture", "Open fixture")):
            id = self.create("question", (780 + i * 290, 170, 265, 195), question=title,
                             asker=dict(name="Replay"), options=[dict(id="yes", label="Yes"), dict(id="no", label="No")])
            opens.append(id)
        self.call("object.update", id=opens[0], props=dict(status="answered", answer=dict(option="yes")))
        self.home()
        self.press("ctrl+a")
        self.ids(set(notes) | set(opens))
        self.notice("s01-copy-skips-open-and-answered-questions", lambda: self.press("ctrl+c"))
        self.copied_notes(len(notes), questions=2)
        base = visible_state(self.objects())
        self.press("ctrl+v")
        one, new1, first = self.copies(base, notes)
        require(all(value > 0 for value in first), f"first paste did not offset: {first}")
        self.shot("s01-only-notes-pasted", self.selected)
        self.press("ctrl+v")
        two, new2, second = self.copies(one, notes)
        require(all(b > a for a, b in zip(first, second)), f"repeat paste overlaps its predecessor: {first}, {second}")
        self.shot("s03-repeat-paste-offset", self.selected)
        move = (240, 28), (900, 28)
        self.window.drag(*move)
        self.window.drag(*move)
        self.shot("s04-source-panned-out-of-view", self.deselected)
        self.press("ctrl+v")
        _, new3, _ = self.copies(two, notes)

        def revealed(image):
            bounds = self.outline(image)
            require(bounds and 0 < bounds[0] < bounds[2] < image.width and 0 < bounds[1] < bounds[3] < self.view(image),
                    f"pasted selection is not fully above the dock: {bounds}")
            return dict(bounds=bounds, dock_top=self.view(image))

        self.shot("s04-copies-revealed-in-viewport", revealed)
        self.ids(set(new3))
        for prior in (two, one, base):
            self.press("ctrl+z")
            self.state_is(prior, "one Undo removes precisely the last paste")
        for id in opens:
            self.call("object.delete", id=id)
        self.evidence("S1/S3/S4", skipped_questions=opens, first_copies=sorted(new1), second_copies=sorted(new2),
                      offsets=[first, second], revealed_copies=sorted(new3))

    def scope(self, notes):
        west, middle, east = notes
        group = self.create("group", (0, 0, 1, 1), title="Scope fixture", padding=48, members=[west, middle])

        def enter(ids):
            self.home()
            self.pick(group, header=True)
            self.ids({group})
            self.menu("Board", "Enter Group")
            self.press("ctrl+a")
            self.ids(set(ids))

        enter([west, middle])
        self.shot("s12-two-members-selected-before-host-update", self.selected)
        self.call("object.update", id=group, props=dict(members=[middle]))

        def one_member(image):
            bounds = self.outline(image)
            width = self.initial[middle]["frame"]["w"]
            require(bounds and abs(bounds[2] - bounds[0] - width) <= 4,
                    f"the removed member is still selected: {bounds}")
            return dict(bounds=bounds, selected=middle)

        self.shot("s12-selection-pruned-by-host-update", one_member)
        self.ids({middle})
        baseline = visible_state(self.objects())
        left, top, right, _ = self.receipt["frames"]["s12-selection-pruned-by-host-update"]["bounds"]
        x, y = (left + right) // 2, top + 12
        win = self.window
        win.xdo("mousemove", "--window", win.id, x, y, "mousedown", 1, "sleep", ".08", "mousemove",
                "--window", win.id, x + 37, y + 22, "sleep", ".08", "mouseup", 1)

        def moved():
            now = visible_state(self.objects())
            require(now[middle]["frame"] != baseline[middle]["frame"], "remaining member did not drag")
            require(now[west] == baseline[west], "drag changed the removed member")

        self.wait("drag moves only the remaining member", moved)
        self.press("ctrl+z", "Escape")
        self.state_is(baseline, "undo restores the in-scope drag")
        scope_lands = {}
        for label, shortcut in (("find", "ctrl+f"), ("go-to", "ctrl+p"), ("new-note", "ctrl+shift+n")):
            enter([middle])
            self.press(shortcut)
            if label == "new-note":
                def editor(image):
                    require(scrimmed(win, image), "note editor closed")
                    return dict(editor=True)

                self.shot("n12-new-note-editor", editor)
                self.type("Scope exit note")
                self.press("Return")
                self.type("A fresh canvas tile")
                self.press("ctrl+Return")

                def created():
                    new = self.objects().keys() - baseline.keys()
                    require(len(new) == 1, f"one new note expected: {new}")
                    return next(iter(new))

                landed = self.wait("new note reached the host", created)
                self.home()
                require(landed not in self.objects()[group]["props"]["members"], "new note was kept in the entered group")
            else:
                self.type(self.initial[east]["props"]["title"])

                def picker(image):
                    state = switcher_state(win, image)
                    require(state and len(state["rows"]) == 1, f"{label} did not narrow to the outside note")
                    return dict(picker=state)

                self.shot(f"n12-{label}-outside-result", picker)
                self.press("Return")
                landed = east
            self.ids({landed})
            self.press("ctrl+a")
            scope_lands[label] = self.ids(set(notes) | {landed})
            self.shot(f"n12-{label}-select-all-on-board", self.selected)
            if label == "new-note":
                self.call("object.delete", id=landed)
        self.call("object.delete", id=group)
        require(set(self.objects()) == set(notes), "group cleanup removed a note or left an extra tile")
        self.evidence("S12/N12", removed=west, kept=middle, resumed_whole_board_selection=scope_lands)

    def terminal_and_groups(self, notes, sessions, received, mode):
        markdown = "# Long replay note\n\nTwo literal markers: \x1b[200~ and \x1b[201~\n" + "".join(
            f"Line {line:02d}: context beyond the first preview.\n" for line in range(1, 93))
        note = self.create("note", (310, 75, 174, 110), title="Long replay note", markdown=markdown)
        terminal = self.create("terminal", (590, 65, 286, 214), title="M8 private PTY")
        inner = self.create("group", (0, 0, 1, 1), title="Terminal only", padding=45, members=[terminal])
        outer = self.create("group", (0, 0, 1, 1), title="Nested terminal only", padding=45, members=[inner])
        self.wait("private terminal attached", lambda: owned_terminal_pid(sessions(), self.box.home, self.board, terminal, 1))
        self.home()
        self.pick(outer, header=True)
        self.ids({outer})
        sentinel = "Terminal-only copy leaves this text alone"
        self.set_clip(sentinel)
        start, baseline = len(self.wire.records()), self.call("board.get")
        self.notice("s07-terminal-only-copy-keeps-clipboard", lambda: self.press("ctrl+c"))
        self.did_not_write(start, baseline)
        self.expect_text(sentinel)
        self.pick(outer, notes[0], header=True)
        self.ids({outer, notes[0]})
        self.notice("s06-copy-note-with-nested-terminal-only-group", lambda: self.press("ctrl+c"))
        self.copied_notes(1, terminals=1)
        before = visible_state(self.objects())
        self.press("ctrl+v")
        _, copies, _ = self.copies(before, notes[:1])
        self.ids(set(copies))
        self.shot("s06-no-empty-group-pasted", self.selected)
        self.press("ctrl+z")
        self.state_is(before, "undo removes the note and no empty groups remain")
        require(set(sessions()) == {f"canvas-{terminal}"}, "copy created or lost a terminal session")
        self.call("object.delete", id=outer)
        self.call("object.delete", id=inner)
        self.home()
        self.evidence("S6/S7", nested=[outer, inner], copies=sorted(copies), preserved_clipboard=sentinel,
                      sessions=sorted(sessions()))

        self.pick(note)
        self.press("ctrl+shift+m")
        self.shot("s05-full-note-staged", lambda im: self.chips(im, 1))
        self.pick(terminal)
        x, y, w, h = self.rect(terminal)
        crop = (x + 2, y + TILE_HEADER, x + w - 2, y + h - 2)

        def terminal_mode(image, enabled):
            glyphs = terminal_glyphs(image, crop, TERMINAL_PROMPT if enabled else MODE_OFF)
            return dict(terminal_mode=enabled, terminal_ink=glyphs.histogram()[255])

        self.type("typing stays in one PTY")
        typed = b"typing stays in one PTY"
        self.wait("private reader received typing including Space", lambda: require(received.read_bytes() == typed,
                                                                                    "typing missed the private PTY"))
        mode.write_text("l", encoding="ascii")
        self.shot("s11-terminal-has-disabled-bracketed-paste", lambda im: terminal_mode(im, False))
        start = len(self.wire.records())
        self.notice("s11-mode-disabled-paste-refused", lambda: self.menu("Edit", PASTE))
        self.shot("s11-refusal-keeps-staged-mention", lambda im: self.chips(im, 1))
        require(received.read_bytes() == typed, "mode-disabled Paste Mentions wrote PTY input")
        mode.write_text("h", encoding="ascii")
        self.shot("s11-terminal-has-restored-bracketed-paste", lambda im: terminal_mode(im, True))
        self.menu("Edit", PASTE)

        def paste_bytes():
            data = received.read_bytes()[len(typed):]
            require(data.startswith(OPEN) and data.endswith(CLOSE), f"not one framed paste: {data!r}")
            require(data.count(OPEN) == data.count(CLOSE) == 1, "extra bracketed-paste markers escaped sanitation")
            text = data[len(OPEN):-len(CLOSE)]
            require(b"\x1b" not in text and b"Line 70: context beyond the first preview." in text,
                    "note was still preview-truncated or contained escape bytes")
            require(b"Line 92:" not in text and b"more line" in text.lower(), "host-style truncation marker is missing")
            require(text.endswith(b"</canvas-mentions>\r"), "mention block is incomplete")
            return data

        pasted = self.wait("restored mode accepted the full note in a single paste", paste_bytes)
        self.shot("s05-s11-restored-paste-consumes-mention", lambda im: self.chips(im, 0))
        quiet(self.window.process)
        require(received.read_bytes() == typed + pasted, "extra bytes followed the framed paste")
        require(not self.requests(start, m7.TRAY_WRITES | {"agent.prompt"}) and not self.call("tray.list")["mentions"],
                "Paste Mentions sent a Prompt or changed the host tray")
        (self.box.out / "s05-s11-paste-pty.bin").write_bytes(typed + pasted)
        self.menu("Edit", "Write Prompt")
        self.type("M8 receipt recovery")
        start = len(self.wire.records())
        self.press("ctrl+Return")
        params, reply = self.wait("Prompt send is available after Paste Mentions", lambda: self.exchange(start, "agent.prompt"))
        require(params["target"] == terminal and "M8 receipt recovery" in params["text"], f"wrong recovered Prompt: {params}")
        self.shot("n02-prompt-reaches-host-after-paste")
        self.press("Escape", m7.LEAVE)
        self.call("object.delete", id=note)
        self.evidence("S5/S11/N2", terminal=terminal, disabled_pty_bytes=0, framed_paste_bytes=len(pasted),
                      prompt_host_reply=reply, raw_capture="s05-s11-paste-pty.bin",
                      limits="The live mode-off and mode-restored paths are covered. Writer timeout and the parser publication race require focused Rust tests.")
        return terminal

    def clipboard_sanitizes(self, anchor):
        self.home()
        self.pick(anchor, header=True)
        self.ids({anchor})
        self.press("Escape")
        source = self.box.cwd / "fixture.txt"
        source.write_text("A private file fixture.\n", encoding="utf-8")
        isolated = self.box.scratch / "outside-board.txt"
        isolated.write_text("Another private file fixture.\n", encoding="utf-8")
        payload = []
        for i, (kind, props) in enumerate((
            ("code", dict(path=str(source))), ("code", dict(path=str(isolated))),
            ("code", dict(path=source.name)), ("browser", dict(url="about:blank", profile="replay-profile")),
            ("html", dict(html="<p>Static replay fixture</p>", allowNetwork=["example.invalid"])),
        )):
            op = object_op(kind, (100 + i * 155, 210, 142, 115), **props)["params"]
            payload.append(dict(id=f"fixture-{i}", type=kind, rev=1, frame=op["frame"], props=props))
        self.set_clip("easl-canvas:1\n" + json.dumps(dict(terminals=0, objects=payload)))
        baseline = visible_state(self.objects())
        start = len(self.wire.records())
        self.press("ctrl+v")
        _, reply = self.wait("one external paste batch", lambda: self.exchange(start, "object.batch"))
        require(reply["ok"], f"the safe remainder did not commit atomically: {reply}")

        def sanitized():
            now = visible_state(self.objects())
            require(baseline.items() <= now.items(), "an external paste rewrote an original tile")
            added = {id: o for id, o in now.items() if id not in baseline}
            code = [o["props"]["path"] for o in added.values() if o["type"] == "code"]
            require(len(added) == 4 and sorted(code) == sorted([str(source), source.name])
                    and {o["type"] for o in added.values()} == {"code", "browser", "html"},
                    f"paste must keep in-root paths and refuse the out-of-root path: {added}")
            safe = {o["type"]: self.call("object.get", id=id)["object"]["props"]
                    for id, o in added.items() if o["type"] != "code"}
            require(safe["browser"]["url"] == "about:blank" and not safe["browser"].get("profile"),
                    "paste granted the browser an external profile")
            require(safe["html"]["html"] == "<p>Static replay fixture</p>" and not safe["html"].get("allowNetwork"),
                    f"paste changed the HTML or let it opt into networking: {safe['html']}")
            return safe
        # Read the actual footer; a changed pixel alone does not establish the skip reason.

        safe = self.wait("external clipboard paste is sanitized at the host", sanitized)
        notice = "Pasted objects. Omitted network access and profiles. Skipped 1 object with an unsafe path."
        self.shot("s08-sanitized-inert-clipboard-paste", lambda im: self.selected(im) | self.footer_says(im, notice))
        self.press("ctrl+z")
        self.state_is(baseline, "one Undo removes the full sanitized paste")
        self.evidence("S8", persisted_props=safe, accepted_in_root_absolute=True, discarded_out_of_root=1, notice=notice)

    def large_mentions(self, terminal, received):
        bodies = [f"Private ledger body {i:03d}" for i in range(304)]
        ops = [object_op("note", (64 + (i % 20) * 18, 465 + (i // 20) * 12, 153, 97),
                         title=f"Ledger {i:03d}", markdown=body) for i, body in enumerate(bodies)]
        for start in range(0, len(ops), 50):
            self.call("object.batch", ops=ops[start:start + 50])
        self.home()
        self.press("ctrl+a")
        ids = {id for id, o in self.initial.items() if o["type"] != "group"}
        self.ids(ids)
        require(len(ids) == 308, f"expected a 308-object staging fixture, got {len(ids)}")
        baseline = self.view(self.window.capture())
        start = len(self.wire.records())
        self.press("ctrl+shift+m")

        def bounded(image):
            top = self.view(image)
            require(8 < baseline - top <= 120 and self.outline(image) is not None,
                    f"staging {len(ids)} tiles must grow the dock without covering the canvas: {baseline} -> {top}")
            return dict(dock_top=top, baseline=baseline, selected=len(ids))

        self.shot("s02-large-selection-keeps-canvas-visible", bounded)
        self.menu("Edit", "Clear Mentions")

        def cleared(image):
            top = self.view(image)
            require(abs(top - baseline) <= 2, "clearing mentions did not restore the dock")
            return dict(dock_top=top)

        self.shot("s02-clear-restores-dock-height", cleared)
        require(not self.requests(start, m7.TRAY_WRITES) and not self.call("tray.list")["mentions"],
                "large private selection leaked into the shared host tray")
        self.evidence("S2", staged_selection_size=len(ids), before=baseline,
                      after=self.receipt["frames"]["s02-large-selection-keeps-canvas-visible"]["dock_top"])

        self.press("ctrl+shift+m")
        self.shot("s2-308-mentions-staged", bounded)
        self.pick(terminal)
        held = len(received.read_bytes())
        start = len(self.wire.records())
        self.menu("Edit", PASTE)

        def framed():
            data = received.read_bytes()[held:]
            require(data.startswith(OPEN) and data.endswith(CLOSE), "large paste is not one complete PTY frame")
            require(data.count(OPEN) == data.count(CLOSE) == 1, "large paste has extra framing")
            text = data[len(OPEN):-len(CLOSE)]
            require(b"\x1b" not in text and text.endswith(b"</canvas-mentions>\r"), "large paste is not inert and complete")
            require(all(body.encode() + b"\r" in text for body in bodies), "large paste lost a ledger body")
            return data

        data = self.wait("large selection arrived in the terminal", framed)
        self.shot("s2-308-mentions-consumed", lambda im: self.chips(im, 0))
        quiet(self.window.process)
        require(received.read_bytes()[held:] == data, "extra PTY bytes after the large paste")
        require(not self.requests(start, m7.TRAY_WRITES | {"agent.prompt"}), "large paste changed the host tray or sent a prompt")
        pending, order, peak = set(), [], 0
        for connection, kind, message in self.wire.records()[start:]:
            key = connection, message.get("id")
            if kind == "request" and message["method"] == "object.get":
                order.append(message["params"]["id"])
                pending.add(key)
                peak = max(peak, len(pending))
            elif kind == "reply":
                pending.discard(key)
        require(not pending and 1 < peak <= 8, f"note reads were not bounded and overlapping: peak={peak}")
        headings = [line.split()[2].decode() for line in data[len(OPEN):-len(CLOSE)].splitlines() if b"] note obj_" in line]
        require(headings == order and len(order) == len(ids) - 1, "large paste changed the fetched note order")
        self.evidence("S2-note-fetch", staged=len(ids), note_bodies=len(order), peak_in_flight=peak,
                      pty_frames=1, pty_bytes=len(data))
        self.press(m7.LEAVE)

    def scoped_protocol(self):
        viewer = "vw_m8_protocol"

        def batch(step, ops, **extra):
            state = self.call("board.get")
            return reply_to(self.host, "object.batch", board=self.board, opening=state["opening"],
                            rev=state["revision"], viewer=viewer, step=step, ops=ops, **extra)

        baseline = self.call("board.get")
        good = object_op("note", (40, 2600, 155, 100), title="$1", markdown="$0")
        good["params"]["parent"] = "$1"
        group = object_op("group", members=["$0"], title="$0")
        bad = object_op("arrow", (20, 2600, 90, 90))
        bad["params"]["props"] = "not an object"
        refused = batch(1, [good, group, bad], objectRefs=True)
        require(refused and refused.get("ok") is False and refused["error"]["code"] == "invalid_params"
                and "props" in refused["error"]["message"], f"malformed arrow was not rejected as props: {refused}")
        require(self.call("board.get") == baseline, "malformed arrow partially committed its batch")

        accepted = batch(1, [good, group], objectRefs=True)
        require(accepted and accepted.get("ok") is True, f"explicit objectRefs support is missing: {accepted}")
        note, parent = [row["object"] for row in accepted["result"]["results"]]
        current = self.objects()
        require(current[note["id"]]["parent"] == parent["id"] and note["props"]["title"] == "$1"
                and current[parent["id"]]["props"]["members"] == [note["id"]] and parent["props"]["title"] == "$0"
                and self.call("object.get", id=note["id"])["object"]["props"]["markdown"] == "$0",
                "explicit object references rewrote literal strings or lost relationship fields")
        require(accepted["result"]["revision"] == baseline["revision"] + 1, "explicit paste was not one revision")

        def group_pair(step, **extra):
            response = batch(step, [object_op("group", members=[note["id"]]),
                                    object_op("group", members=["$0"], title="$0")], **extra)
            require(response and response.get("ok") is True, f"group-only scoped call failed: {response}")
            a, b = [row["object"] for row in response["result"]["results"]]
            require(b["props"]["members"] == [a["id"]], "group-only batch lost its member reference")
            return a["id"], b["props"]["title"]

        explicit, literal = group_pair(2, objectRefs=True)
        legacy, substituted = group_pair(3)
        require(literal == "$0" and substituted == legacy, "group-only references still depend on the mix of object types")
        self.evidence("S9/S10", explicit_note=note["id"], explicit_group=explicit, explicit_title=literal,
                      legacy_title=substituted, bad_arrow_refusal=refused["error"])


def journey(box, viewer, easld, receipt, save, *, zmx):
    receipt["executables"] = {name: sha256(path) for name, path in
                              (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    bin_dir = box.home / ".local/bin"
    bin_dir.mkdir(parents=True)
    (bin_dir / "zmx").symlink_to(zmx)
    config = box.home / "m8-config"
    config.mkdir()
    modifiers = dict(control=True, shift=True, alt=False, platform=False, function=False)
    (config / "shortcuts.json").write_text(json.dumps(dict(overrides={ZOOM_ID: dict(key="f8", modifiers=modifiers)})),
                                           encoding="utf-8")
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, board, namespace, sessions = host
        received, mode = private_reader(box)
        display, env = software_display(box, stack)
        env = dict(env, PATH=f"{bin_dir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace),
                   EASL_DESKTOP_CONFIG_DIR=str(config))
        wire = AttentionWire(box.home / "viewer.sock", endpoint).start(box, stack)
        replay = Replay(box, endpoint, board, wire, receipt, save)
        notes = [replay.create("note", rect, title=title, markdown=f"Notes from {title}") for title, rect in (
            ("West ledger", (64, 140, 105, 86)), ("Middle ledger", (310, 245, 124, 88)),
            ("East depot", (606, 390, 172, 99)),
        )]
        proc, replay.log = stack.enter_context(box.child("m8-viewer", viewer, "--socket", wire.path,
                                                        "--board", board, "--no-recent", env=env))
        replay.window = Window(box, display, proc)
        replay.home()
        replay.zoom(notes[1])
        replay.home()
        replay.arrange(notes)
        replay.duplicate(notes)
        replay.clipboard(notes)
        replay.scope(notes)
        replay.absolute_paths()
        replay.clipboard_sanitizes(notes[0])
        terminal = replay.terminal_and_groups(notes, sessions, received, mode)
        replay.large_mentions(terminal, received)
        replay.scoped_protocol()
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
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)), "M8 behavior on private X11",
               dict(ok=False, frames={}, cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
