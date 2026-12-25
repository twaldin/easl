#!/usr/bin/env python3
"""Replay M11 using private X11/Xwayland, easld and zmx, with screenshots and a JSON receipt."""

import argparse
import csv
from contextlib import ExitStack
import os
from pathlib import Path
import re
import signal
import sys
import threading
import time
from itertools import groupby

from PIL import ImageOps

sys.dont_write_bytecode = True

import prove_m10_x11 as m10
from prove_attention_x11 import AttentionWire, BADGE_COLORS, OPTIONS, dots
from prove_m9_x11 import read_ink
from prove_x11 import (config_dir, 
    BROWSER_DRAWER, BROWSER_SWATCHES, COLORS, SIGNALS, TERMINAL_PROMPT, TILE_HEADER, PerfBoard, Window, browser_drawer,
    identical, interrupts, isolate, match, owned_terminal_board, owned_terminal_pid, quiet, record, require,
    rpc, scrimmed, sha256, software_display, terminal_glyphs,
)

LASSO = "Lasso Selection"
STROKE = ((240, 424), (305, 401), (365, 456), (435, 408), (500, 467))


def normalized(text):
    return " ".join(re.findall(r"[a-z0-9]+", text.lower()))


def words(image, crop, phrase, *, lines=None):
    lines = list(m10.text_lines(image, crop)) if lines is None else lines
    found = [bounds for text, bounds in lines if normalized(phrase) in normalized(text)]
    require(len(found) == 1, f"expected one {phrase!r} in {crop}, saw {lines!r}")
    return found[0]


def reading(image, crop, phrase):
    bounds = words(image, crop, phrase)
    return dict(text=phrase, height=bounds[3] - bounds[1], bounds=bounds)


def menu_buttons(image, crop, *labels):
    rows = csv.DictReader(read_ink(image.crop(crop), page=11, tsv=True).splitlines(), delimiter="\t")
    buttons = {normalized(row["text"]): tuple(
        round(crop[i] + (int(row[pos]) + int(row[size]) / 2 - 16) / 4)
        for i, (pos, size) in enumerate((("left", "width"), ("top", "height"))))
        for row in rows if row["text"]}
    require(all(label.lower() in buttons for label in labels),
            f"could not read {labels!r} in the compact menu strip: {buttons!r}")
    return {label: buttons[label.lower()] for label in labels}


class LandingGate(AttentionWire):
    def __init__(self, path, upstream):
        super().__init__(path, upstream)
        self.held_read = threading.Event()
        self.release_read = threading.Event()
        self.target = None
        self.waiting_for = None

    def arm(self, board):
        with self.lock:
            self.target = board, max(connection for connection, _, _ in self.trace)

    def before_request(self, connection, request):
        with self.lock:
            if self.target is None or request["method"] != "board.get":
                return
            board, previous = self.target
            if connection <= previous or request["params"].get("board") != board:
                return
            self.target = None
            self.waiting_for = connection, request["id"]
        self.held_read.set()
        require(self.release_read.wait(10), "attention landing was never released")


class Replay(m10.Replay):
    def move(self, point):
        self.window.xdo("mousemove", "--window", self.window.id, *point)

    def resize(self, width):
        win = self.window
        win.xdo("windowsize", "--sync", win.id, width, win.height)
        win.width = width
        win.canvas_height = win.height - (96 if width <= 660 else 66)
        quiet(win.process)

    def menu_command(self, menu, title, scale, *, label=None, click=True, checked=None):
        win = self.window
        index = {"View": 3, "Board": 4}[menu]
        cell = 44 * scale / 100
        width = min(round(384 * scale / 100), win.width - 24)
        left = min(round(12 + cell * index), win.width - width - 12)
        right, bottom = left + width, win.canvas_height
        if win.width <= 660 and scale == 150:
            strip = (10, win.height - 23, win.width - 8, win.height - 3)
            button = self.wait(f"{menu} button in compact footer", lambda: menu_buttons(win.capture(), strip, menu)[menu])
        else:
            button = (12 + (index + .5) * cell, bottom + 32 * scale / 100)
        self.click(*button)

        def check(image):
            x, top = left + 3, bottom - 5
            require(match(image.getpixel((x, top)), "panel"), f"{menu} menu is closed")
            while top > 1 and match(image.getpixel((x, top - 1)), "panel"):
                top -= 1
            crop = (left + 5, top, right - 5, bottom - 2)
            text = list(m10.text_lines(image, crop))
            bounds = words(image, crop, title, lines=text)
            if checked is not None:
                if not checked:
                    self.unchecked_label_right = bounds[2]
                require((bounds[2] > self.unchecked_label_right + 6) == checked,
                        f"{title} checkmark: expected {checked}, saw {text!r}")
            require(12 <= left < right <= win.width - 12 and bounds[2] <= right - 5,
                    f"menu label is clipped at width {win.width}: {bounds}")
            return dict(command=title, bounds=bounds, menu=(left, top, right, bottom), checked=checked)

        quiet(win.process)
        try:
            info = check(win.capture())
        except AssertionError:
            win.xdo("mousemove", "--window", win.id, left + 45, bottom - 15, "click", "--repeat", 24, 5)
            info = self.wait(f"scroll {menu} to {title}", lambda: check(win.capture()))
        if label:
            self.shot(label, check)
        if click:
            self.click(*m10.center(info["bounds"]))
        return info

    def surface(self, name, crop, phrase, *, modal=False):
        def check(image):
            if modal:
                require(scrimmed(self.window, image), f"{phrase} dialog is closed")
            return reading(image, crop, phrase)
        self.shot(name, check)
        return self.receipt["frames"][name]["height"]

    def one_new(self, before, kind):
        def check():
            added = [obj for id, obj in self.objects().items() if id not in before]
            require(len(added) == 1 and added[0]["type"] == kind, f"expected one new {kind}, got {added!r}")
            return added[0]
        return self.wait(f"persisted new {kind}", check)

    def tab_bounds(self, image, *, count, active):
        win = self.window
        y = win.canvas_height + 10
        chips = [(color, tuple(points)) for color, points in groupby(range(8, win.width - 8),
                 key=lambda x: image.getpixel((x, y))) if color in (COLORS["focus"], COLORS["header"])]
        observed = [(color, points[0], points[-1] + 1) for color, points in chips if len(points) >= 24]
        for i in range(1, len(observed)):
            if observed[i][1] - observed[i - 1][2] > 10:
                observed = observed[:i]
                break
        require(len(observed) == count and [i for i, item in enumerate(observed) if item[0] == COLORS["focus"]]
                == [active], f"expected {count} tabs with {active} active, got {observed}")
        return [(left, right) for _, left, right in observed]

    def tab_ready(self, count, active):
        self.move((4, 150))
        return self.wait(f"tab {active + 1} of {count}", lambda: self.tab_bounds(self.window.capture(),
                                                                                count=count, active=active))

    def open_board(self, title):
        self.press("ctrl+shift+o")
        self.type(title)
        self.press("Return")

    def chrome_surfaces(self, config, note, tile, code, browser, seen, dialog):
        win = self.window
        surfaces, bodies = {}, {}
        for scale in (100, 150):
            if scale == 150:
                for old, new in zip(m10.LEVELS, m10.LEVELS[1:]):
                    self.change_chrome(config, m10.INCREASE, old, new, key="ctrl+alt+equal")
            self.home()
            self.move((6, 140))
            local = {}
            for id, name in ((note, "note"), (tile, "terminal"), (code, "code"), (browser, "page")):
                x, y, w, h = self.rect(id)
                top = y + TILE_HEADER + (36 if name == "page" else 3)
                local[name] = tuple(map(round, (x + 4, top, x + w - 12, y + h - 15)))

            def body_pixels(image):
                terminal_glyphs(image, local["terminal"], TERMINAL_PROMPT)
                words(image, local["note"], "Ledger body")
                words(image, local["code"], "ledger")
                crops = {name: image.crop(crop) for name, crop in local.items()}
                page_colors = set(crops["page"].getdata())
                require(all(color in page_colors for color in BROWSER_SWATCHES), "browser surface has not painted")
                if bodies:
                    for name in local:
                        require(identical(crops[name], bodies[name]), f"{name} body pixels changed with Chrome size")
                return dict(crops=local, equal_to_100=bool(bodies))

            image = self.shot(f"chrome-{scale}-tile-bodies", body_pixels)
            if not bodies:
                bodies = {name: image.crop(crop) for name, crop in local.items()}
            self.press("ctrl+shift+n")
            modal = (48, 40, win.width - 48, 420)
            sizes = dict(note=self.surface(f"chrome-{scale}-note-editor", modal, "New note", modal=True))
            self.press("Escape", "ctrl+j")
            drawer = (win.width - 390, 8, win.width - 6, 460)
            sizes["needs_you"] = self.surface(f"chrome-{scale}-needs-you", drawer, "Needs you")
            sizes["ask_detail"] = self.surface(f"chrome-{scale}-ask-detail", drawer, "Do it now")
            self.press("Escape")
            self.home()
            self.click_tile(browser)

            def stream_for_browser():
                matches = [stream for params, stream in seen("surface.stream") if params["id"] == browser]
                require(matches, "no private browser stream")
                return matches[-1]

            stream = self.wait("private browser stream", stream_for_browser)
            tag = f"m11-{scale}"
            dialog(stream, tag, "confirm", dict(accept=False), origin="https://example.test", message="Review page item")
            sizes["page_dialog"] = self.surface(f"chrome-{scale}-page-dialog", modal, "Review page item", modal=True)
            self.press("Escape")
            self.wait("host delivered the page dialog answer", lambda: require(
                any(params == dict(stream=stream, dialog=tag, accept=False) for params, _ in seen("surface.answer")),
                "missing page dialog cancel"))
            self.press("ctrl+Escape", "Escape")
            self.pick(note, header=True)
            self.press("ctrl+d")
            sizes["board_notice"] = self.surface(f"chrome-{scale}-board-notice",
                (round(6 * 44 * scale / 100) + 14, win.canvas_height + 20, win.width - 8, win.height),
                "Duplicated objects")
            self.press("ctrl+z", "Escape")
            self.wait("notice fixture leaves no duplicate", lambda: require(
                self.objects().keys() == self.initial.keys(), "the duplicate was not undone"))
            surfaces[scale] = sizes
        self.scaled("chrome-surfaces", surfaces)

    def scaled(self, label, observations):
        for surface, height in observations[100].items():
            require(observations[150][surface] >= height * 1.25,
                    f"{surface} text did not grow with Chrome size: {observations!r}")
        self.evidence(label, ink_heights=observations)

    def empty_dock(self, config):
        win = self.window
        sizes = {}

        def target_center():
            left, top = win.width - 165, 125
            badge = win.capture().crop((left, top, win.width - 16, win.canvas_height))
            badge = badge.getchannel("R").point(lambda value: 255 if value >= 215 else 0)
            bounds = badge.getbbox()
            require(bounds and bounds[2] - bounds[0] >= 45, "missing No target control")
            x, y = m10.center(bounds)
            return x + left, y + top

        for scale in (100, 150):
            if scale == 150:
                for old, new in zip(m10.LEVELS, m10.LEVELS[1:]):
                    self.change_chrome(config, m10.INCREASE, old, new, key="ctrl+alt+equal")
            self.press("ctrl+i")
            crop = (24, 125, win.width - 16, win.canvas_height)
            title = "No terminal on this board"
            inline = self.surface(f"chrome-{scale}-prompt-no-terminal", crop, title)
            self.click(*self.wait("Prompt target control", target_center))

            frame = f"chrome-{scale}-prompt-no-targets"
            targets = self.surface(frame, crop, "No terminals")
            self.click(*self.wait("still-open target control", target_center))
            self.type("@unfindable")
            missing = self.surface(f"chrome-{scale}-prompt-no-match", crop, "No matching tile")
            self.press("ctrl+a", "BackSpace", "Escape", "Escape")
            sizes[scale] = dict(no_terminal=inline, no_targets=targets, no_match=missing)
        self.scaled("prompt-empty-states", sizes)

    def narrow(self, second):
        win = self.window
        for width in (360, 384, 408):
            self.resize(width)
            self.menu_command("View", "Go to Next Needs-You", 150, label=f"narrow-{width}-menu-top", click=False)
            self.press("Escape")
            self.menu_command("View", m10.DIAGONAL, 150, label=f"narrow-{width}-menu-long-row", click=False)
            self.press("Escape")
            self.menu_command("View", "Exit Group", 150, label=f"narrow-{width}-menu-bottom", click=False)
            self.press("Escape")
        self.resize(480)
        self.open_board("Tab title")
        self.tab_ready(2, 1)

        def check(image):
            (first, first_right), (left, right) = self.tab_bounds(image, count=2, active=1)
            title = words(image, (left, win.canvas_height + 5, right - 20, win.canvas_height + 36), "Tab title")
            inactive = words(image, (first, win.canvas_height + 5, first_right - 20, win.canvas_height + 36), "Chrome")
            menu = menu_buttons(image, (10, win.height - 36, win.width - 8, win.height - 3), "View", "Board", "Window")
            y = win.canvas_height
            require(match(image.getpixel((4, y + 3)), "panel") and not match(image.getpixel((4, y - 3)), "panel"),
                    "480 px footer did not reserve its three rows")
            x = right - 15
            for close in (x, first_right - 15):
                mark = image.crop((close - 5, y + 12, close + 6, y + 28))
                require(sum(min(p) >= 105 for p in mark.getdata()) >= 5, "tab close glyph did not paint")
            footer = reading(image, (win.width - 165, y + 28, win.width - 7, win.height - 26), "Zoom")
            status = reading(image, (8, y + 28, win.width - 166, win.height - 26), "Live")
            require(title[2] < x - 4, "tab title overlaps the close control")
            return dict(board=second, title=title, inactive_title=inactive, close=[x, y + 20], footer=footer,
                        status=status, menu_buttons=menu)

        self.shot("narrow-480-title-close-footer", check)
        self.click(*self.receipt["frames"]["narrow-480-title-close-footer"]["close"])
        self.tab_ready(1, 0)
        self.shot("narrow-480-close-button-worked", lambda image: dict(tabs=self.tab_bounds(image, count=1, active=0)))
        self.resize(960)

    def initial_fit(self, launch, anchor):
        win = self.window
        canvas = (8, 8, win.width - 8, self.view(win.capture()) - 2)
        snapshot = self.objects()
        camera = PerfBoard(snapshot.values()).fit(win)
        require(camera[0] == .5, f"saved 150% must force this fixture to 50% fit: {camera}")
        zoom, dx, dy = camera
        content = snapshot[anchor]["frame"]
        point = (round(dx + zoom * (content["x"] + content["w"] / 2)),
                 round(dy + zoom * (content["y"] + content["h"] / 2)))

        def painted(image):
            require(match(image.getpixel(point), "body"), "initial fit fixture has not painted")
            return dict(self.chrome(image, 150), anchor_sample=point, crop=canvas)

        self.press("Home")
        expected = self.shot("fit-150-reference-home", painted).crop(canvas)
        win.quit()
        for index in range(1, 9):
            launch(f"fit-launch-{index}", scale=150)
            image = self.shot(f"fit-150-initial-{index}", painted)
            require(identical(image.crop(canvas), expected), f"launch {index}: first painted board differs from Home")
            self.window.quit()
        self.evidence("initial-fit", launches=8, saved_chrome=150, canvas=canvas, pixel_identical=True)

    def restart(self, tile, sessions, received):
        win = self.window
        x, y, w, h = self.rect(tile)
        header = tuple(map(round, (x + w - 66, y + 2, x + w - 2, y + TILE_HEADER - 2)))
        pid = lambda: owned_terminal_pid(sessions(), self.box.home, self.board, tile, 1)
        before = self.wait("live private terminal before restart", pid)
        self.wait("private terminal is ready", lambda: require((received / tile).exists(), "raw PTY not ready"))
        self.click(x + w - 34, y + TILE_HEADER / 2)

        def sheet(image):
            require(scrimmed(win, image), "restart confirmation is closed")
            cropped = ImageOps.autocontrast(image.crop(header).convert("L"))
            text = read_ink(cropped)
            require(normalized(text) == "restart", f"terminal header changed before confirmation: {text!r}")
            require(pid() == before, "the PID changed while confirmation was open")
            crop = (win.width // 2 - 210, win.height // 3, win.width // 2 + 210, 2 * win.height // 3)
            words(image, crop, "Restart terminal")
            return reading(image, crop, m10.RESTART) | dict(before_pid=before, terminal_header=text)

        self.shot("restart-direct-confirmation-not-restarting", sheet)
        self.press("Escape")
        self.wait("cancelling preserves PID", lambda: require(not scrimmed(win, win.capture()) and pid() == before,
                                                               "cancel changed the live terminal"))
        self.click(x + w - 34, y + TILE_HEADER / 2)
        self.shot("restart-direct-confirmation-reopened", sheet)
        self.press("Tab", "Return")

        def replacement():
            current = pid()
            require(current != before, "confirmed Restart did not replace the PID")
            return current

        after = self.wait("confirmed direct-socket Restart replaces the live PID", replacement)
        self.shot("restart-direct-replacement-ready", lambda image: dict(pid=after, glyphs=terminal_glyphs(
            image, tuple(map(round, (x + 3, y + TILE_HEADER, x + w - 3, y + h - 3))), TERMINAL_PROMPT).histogram()[255]))
        self.click_tile(tile)
        self.press("p")
        self.wait("bare p reached the terminal after restart", lambda: require((received / tile).read_bytes() == b"p",
                                                                                "terminal did not receive bare p"))
        self.press("ctrl+shift+Escape")
        self.evidence("direct-restart", before_pid=before, after_pid=after, cancel_preserved_pid=True, typed="p")

    def attention_in_flight(self, wire, other, terminal, sessions):
        win = self.window
        self.open_board("Guard landing")
        self.tab_ready(2, 1)
        self.press("ctrl+1")
        self.tab_ready(2, 0)
        self.home()
        x, y, w, _ = self.rect(terminal)
        before = self.wait("origin terminal is attached", lambda: owned_terminal_pid(
            sessions(), self.box.home, self.board, terminal, 1))
        self.create_question(other, "Guard landing question")
        left, right = self.tab_ready(2, 0)[1]

        def badge(image):
            found = dots(image, (left, win.canvas_height + 7, min(left + 16, right), win.canvas_height + 23),
                         BADGE_COLORS["question"])
            require(found, "background question has not reached the tab")
            return dict(tab_badge=found)

        self.shot("restart-guard-background-ask", badge)
        wire.arm(other)
        try:
            self.press("ctrl+j")
            self.wait("candidate attention landing is held", lambda: require(wire.held_read.is_set(), "no candidate read"))
            self.click(x + w - 34, y + TILE_HEADER / 2)
            self.wait("Restart sheet opens over the origin", lambda: require(scrimmed(win, win.capture()), "no sheet"))
            wire.release_read.set()

            def released():
                require(any(kind == "reply" and (link, payload["id"]) == wire.waiting_for and payload.get("ok")
                            for link, kind, payload in wire.records()), "real candidate board reply has not passed the relay")

            self.wait("candidate reply reaches viewer", released)
            quiet(win.process)

            def guarded(image):
                require(scrimmed(win, image), "attention landing dismissed the live Restart confirmation")
                require(owned_terminal_pid(sessions(), self.box.home, self.board, terminal, 1) == before,
                        "unconfirmed Restart changed the origin PID")
                crop = (win.width // 2 - 210, win.height // 3, win.width // 2 + 210, 2 * win.height // 3)
                return reading(image, crop, "Restart terminal") | dict(before_pid=before, confirmation_open=True)

            self.shot("restart-guard-in-flight-origin", guarded)
        finally:
            wire.release_read.set()
        self.press("Escape")
        self.tab_ready(2, 0)
        self.press("ctrl+j")
        self.tab_ready(2, 1)
        self.surface("restart-guard-attention-lands", (win.width - 390, 8, win.width - 6, 400), "Guard landing question")
        self.evidence("attention-guard", held_candidate_board=other, origin_pid_preserved=before, landed=True)

    def create_question(self, board, question):
        return rpc(self.host, "object.create", board=board, type="question", overlap="allow",
                   frame=dict(x=570, y=174, w=280, h=170),
                   props=dict(question=question, options=OPTIONS, asker=dict(name="Private reviewer"), keep=True))["object"]

    def drag_path(self, points, *, finish=True, shift=False):
        win = self.window
        move = ("mousemove", "--window", win.id)
        args = [*move, *points[0]]
        if shift:
            args += ["keydown", "Shift_L"]
        args += ["mousedown", 1, "sleep", ".055"]
        for point in points[1:]:
            args += [*move, *point, "sleep", ".055"]
        if finish:
            args += ["mouseup", 1]
        if shift:
            args += ["keyup", "Shift_L"]
        win.xdo(*args)

    def draw(self):
        win = self.window
        baseline = self.objects()
        area = (220, 388, 522, 488)
        blank = win.capture().crop(area)
        footer = (277, win.canvas_height + 24, win.width - 8, win.height)
        self.menu_command("Board", "Draw", 100, label="draw-board-menu", click=False)
        self.press("Escape", "p")
        self.surface("draw-p-arms-tool", footer, "Draw Esc")
        self.drag_path(STROKE)
        ink = self.one_new(baseline, "shape")
        id, props = ink["id"], ink["props"]
        require(props.get("kind") == "ink" and len(props["points"]) >= 4, f"not a freehand stroke: {ink}")
        zoom, sx, sy = self.camera
        left, top = ink["frame"]["x"], ink["frame"]["y"]
        painted_points = [(sx + (left + point[0]) * zoom, sy + (top + point[1]) * zoom) for point in props["points"]]
        require(all(any(abs(x - a) <= 4 and abs(y - b) <= 4 for a, b in painted_points) for x, y in STROKE),
                f"board.get points miss the freehand path: {painted_points}")

        def rendered(image):
            for x, y in STROKE:
                point = (x - 6, y - 6, x + 7, y + 7)
                old = blank.crop(tuple(v - area[i % 2] for i, v in enumerate(point)))
                require(not identical(image.crop(point), old), f"no ink near stroke point {(x, y)}")
            return dict(stroke=id, points=props["points"])

        self.shot("draw-ink-at-pointer-points", rendered)
        self.press("ctrl+z")
        self.wait("Undo removes exactly the stroke", lambda: require(self.objects().keys() == baseline.keys(), "ink still exists"))

        def no_ink(image):
            require(identical(image.crop(area), blank), "canvas still paints ink after removing it")
            return dict(crop=area)

        self.shot("draw-undo-clears-rendered-ink", no_ink)
        self.press("ctrl+shift+z")
        restored = self.one_new(baseline, "shape")
        require(restored["id"] == id and restored["props"] == props, f"redo did not restore the stroke: {restored}")
        self.shot("draw-redo-restores-rendered-ink", rendered)
        self.press("v")
        x, y = STROKE[2]
        dx, dy = 53, 38
        self.drag_path(((x, y), (x + dx, y + dy)))

        def moved():
            row = self.objects()[id]
            a, b = ink["frame"], row["frame"]
            require(abs(b["x"] - a["x"] - dx) <= 1 and abs(b["y"] - a["y"] - dy) <= 1
                    and (b["w"], b["h"]) == (a["w"], a["h"]) and row["props"] == props,
                    f"stroke did not translate intact: {a}, {b}")
            return row

        moved_ink = self.wait("move the ink by its path", moved)
        self.click(x + dx, y + dy)
        self.press("ctrl+c", "ctrl+v")
        copy = self.one_new(baseline.keys() | {id}, "shape")
        require(copy["props"] == props and copy["frame"] != moved_ink["frame"], f"paste changed or hid the stroke: {copy}")
        self.press("Delete")
        self.wait("Delete removes pasted selection only", lambda: require(
            self.objects().keys() == baseline.keys() | {id}, "wrong stroke deleted"))
        self.home()
        zoom, sx, sy = self.camera
        frame = moved_ink["frame"]
        px, py = props["points"][len(props["points"]) // 2][:2]
        self.click(sx + (frame["x"] + px) * zoom, sy + (frame["y"] + py) * zoom)
        self.ids({id})
        self.press("Delete")
        self.wait("click and Delete remove the original ink", lambda: require(
            self.objects().keys() == baseline.keys(), "original ink still exists"))
        self.home()
        self.press("p")
        before = self.call("board.get")
        self.drag_path(STROKE, finish=False)
        try:
            self.shot("draw-preview-before-escape", rendered)
            self.press("Escape")
        finally:
            win.xdo("mouseup", 1)
        self.shot("draw-escape-clears-preview", no_ink)
        require(self.call("board.get") == before, "Escape committed part of the stroke")
        self.press("ctrl+shift+n", "p", "Return", "p", "ctrl+Return")
        note = self.one_new(baseline, "note")
        require(note["props"].get("title") == note["props"].get("markdown") == "p", f"bare p escaped note typing: {note}")
        self.evidence("draw", stroke=id, copied=copy["id"], moved_delta=[dx, dy], note=note["id"], escape_cancelled=True)

    def lasso(self, config, inside, corner, *, enabled, reopen=False):
        self.home()
        ix, iy, iw, ih = self.rect(inside)
        ox, oy, ow, oh = self.rect(corner)
        a = (round(ix - 36), round(oy - 35))
        b = (a[0], round(iy + ih + 32))
        c = (round(ox + ow + 34), b[1])
        path = (a, ((a[0] + b[0]) // 2, (a[1] + b[1]) // 2), b, ((b[0] + c[0]) // 2, b[1]), c)
        label = "reopened" if reopen else "on" if enabled else "off"
        self.menu_command("View", LASSO, 100, label=f"lasso-{label}-view-row", click=False, checked=enabled)
        self.press("Escape")
        self.drag_path(path)
        wanted = {inside} if enabled else {inside, corner}
        self.ids(wanted)
        self.shot(f"lasso-{label}-selection", self.selected)
        if not enabled:
            require(not (config / "lasso-selection").exists(), "fresh Lasso preference should be absent")
            self.menu_command("View", LASSO, 100)
            self.preference(config, "lasso-selection", "1")
        elif not reopen:
            self.drag_path(path, shift=True)
            self.shot("lasso-shift-toggles-selection", self.deselected)
            self.pick(corner, header=True)
            self.drag_path(path, shift=True)
            self.ids({inside, corner})
            self.press("Escape")
            self.drag_path(path, finish=False)
            try:
                self.press("Escape")
            finally:
                self.window.xdo("mouseup", 1)
            self.shot("lasso-escape-cancels-selection", self.deselected)
        else:
            self.menu_command("View", LASSO, 100, checked=True)
            self.preference(config, "lasso-selection", "0")
            self.press("Escape")
            self.drag_path(path)
            self.ids({inside, corner})
        self.evidence(f"lasso-{label}", selection=sorted(wanted), polygon=path)

    def scroll_burst(self, pointer, anchor, *, enabled):
        self.home()
        self.pick(anchor, header=True)
        pointer.move(self.window, (825, 120))
        pointer.scroll(1, 1)
        time.sleep(.3)
        ref = self.wait("selected anchor before dual-axis wheel", lambda: self.selected(self.window.capture()))["bounds"]
        label = "diagonal-on" if enabled else "diagonal-off"
        unit = pointer.scroll(20, 7)

        def translation(image, reference, predicate):
            bounds = self.selected(image)["bounds"]
            delta = [b - a for a, b in zip(reference, bounds)]
            require(delta[:2] == delta[2:] and predicate(*delta[:2]), f"unexpected canvas translation: {delta}")
            return dict(delta=delta[:2], bounds=bounds)

        first_frame = f"{label}-first-axis"
        self.shot(first_frame, lambda image: translation(image, ref, lambda x, y: abs(x) >= 4 and (y != 0) == enabled))
        first = self.receipt["frames"][first_frame]
        time.sleep(.3)
        hardware = pointer.scroll_burst((20, 7), (7, 20))
        fx, fy = first["delta"]

        def combined(x, y):
            return abs(x - 27 * fx / 20) <= 2.5 and (abs(y - 27 * fy / 7) <= 4 if enabled else y == 0)

        self.shot(f"{label}-20x7-then-7x20", lambda image: translation(image, first["bounds"], combined)
                  | dict(xi2=[unit, *hardware]))
        if not enabled:
            self.space_drag(anchor)


def journey(box, viewer, easld, receipt, save, *, zmx):
    receipt["executables"] = {name: sha256(path) for name, path in (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    bin_dir = box.home / ".local/bin"
    bin_dir.mkdir(parents=True)
    (bin_dir / "zmx").symlink_to(zmx)
    config = box.home / "m11-config"
    config_dir(config)
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        daemon, endpoint, primary, namespace, sessions = host
        received = m10.private_terminals(box)
        x11, env = software_display(box, stack)
        env = dict(env, PATH=f"{bin_dir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace), EASL_DESKTOP_CONFIG_DIR=str(config))
        proof = Replay(box, endpoint, primary, None, receipt, save)

        def new_board(title):
            root = box.scratch / title
            root.mkdir()
            return rpc(endpoint, "board.open", root=str(root))["board"]

        def launch(label, *, scale=100, socket=endpoint, display=x11, viewer_env=env):
            proc, proof.log = stack.enter_context(box.child(label, viewer, "--socket", socket, "--board", proof.board,
                                                           "--no-recent", env=viewer_env))
            proof.window = Window(box, display, proc)
            proof.window.canvas_height = proof.window.height - round(44 * scale / 100)

        proof.board = primary
        launch("m11-prompt-empty")
        notice = (20, 18, 580, 150)
        small = proof.surface("chrome-100-empty-board-notice", notice, "Board is empty")
        proof.empty_dock(config)
        large = proof.surface("chrome-150-empty-board-notice", notice, "Board is empty")
        proof.scaled("empty-board-notice", {100: {"notice": small}, 150: {"notice": large}})
        proof.window.quit()
        proof.board = new_board("Chrome fixture")
        note = proof.create("note", (0, 0, 200, 130), title="Ledger note", markdown="Ledger body\n\nCanvas text stays put.")
        terminal = proof.create("terminal", (218, 0, 295, 160), title="Private shell")
        (box.scratch / "Chrome fixture" / "ledger.rs").write_text("fn ledger() -> u32 {\n    42\n}\n")
        code = proof.create("code", (0, 155, 200, 145), path="ledger.rs")
        page = proof.create("browser", (530, 0, 340, 160), title="Private page", url="https://example.test",
                            drawingMachine=BROWSER_DRAWER)
        proof.create_question(proof.board, "Review the item")
        tab = new_board("Tab title")
        with browser_drawer(endpoint, proof.board, (page,)) as (seen, dialog):
            launch("m11-chrome", scale=150)
            proof.change_chrome(config, m10.RESET, 150, 100, key="ctrl+alt+0")
            proof.chrome_surfaces(config, note, terminal, code, page, seen, dialog)
            proof.narrow(tab)
            proof.window.quit()

        proof.board = new_board("Initial fit")
        anchor = proof.create("note", (0, 0, 730, 560), title="Fit anchor", markdown="Fit board at 150 percent")
        launch("m11-fit-reference", scale=150)
        proof.home()
        proof.initial_fit(launch, anchor)

        proof.board = new_board("Draw fixture")
        proof.create("note", (0, 0, 260, 145), title="Draw anchor", markdown="Clear space below")
        terminal = proof.create("terminal", (430, 0, 280, 180), title="Private restart")
        launch("m11-direct-restart-and-draw", scale=150)
        proof.change_chrome(config, m10.RESET, 150, 100, key="ctrl+alt+0")
        proof.home()
        proof.restart(terminal, sessions, received)
        proof.home()
        proof.draw()
        proof.window.quit()

        proof.board = new_board("Guard origin")
        terminal = proof.create("terminal", (0, 0, 340, 180), title="Guard origin shell")
        guard = new_board("Guard landing")
        gate = LandingGate(box.home / "landing.sock", endpoint).start(box, stack)
        launch("m11-attention-guard", socket=gate.path)
        proof.attention_in_flight(gate, guard, terminal, sessions)
        proof.press("Escape")
        proof.window.quit()

        proof.board = new_board("Lasso selection")
        inside = proof.create("note", (35, 155, 100, 75), title="Inside polygon")
        corner = proof.create("note", (215, 0, 100, 75), title="Rectangle corner")
        launch("m11-lasso-default")
        proof.lasso(config, inside, corner, enabled=False)
        proof.lasso(config, inside, corner, enabled=True)
        proof.window.quit()
        launch("m11-lasso-persisted")
        proof.lasso(config, inside, corner, enabled=True, reopen=True)
        proof.window.quit()

        proof.board = new_board("Dual-axis burst")
        anchor = proof.create("note", (0, 0, 200, 130), title="Scroll anchor", markdown="A fixed canvas marker")
        xwayland, pointer = m10.diagonal_display(box, stack, x11)
        viewer_env = dict(env, DISPLAY=xwayland["DISPLAY"])
        viewer_env.pop("XAUTHORITY", None)
        launch("m11-scroll-burst", display=xwayland, viewer_env=viewer_env)
        pointer.move(proof.window, (840, 120))
        pointer.scroll(10, 10)
        quiet(proof.window.process)
        proof.scroll_burst(pointer, anchor, enabled=False)
        proof.menu_command("View", m10.DIAGONAL, 100)
        proof.preference(config, "allow-diagonal-board-scrolling", "1")
        proof.scroll_burst(pointer, anchor, enabled=True)
        proof.window.quit()
        require(daemon.poll() is None, "private host stopped before proof cleanup")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("viewer", "easld", "zmx", "out", "scratch-parent"):
        parser.add_argument(f"--{flag}", required=True, type=Path)
    parser.set_defaults(terminal=False, terminal_regressions=False, notes_only=False, changes_only=False,
                        browser_only=False, html_video=False)
    args = parser.parse_args()
    for flag in ("viewer", "easld", "zmx", "out", "scratch_parent"):
        if not getattr(args, flag).is_absolute():
            parser.error(f"--{flag.replace('_', '-')} must be absolute")
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)), "M11 behavior on private X11",
               dict(ok=False, frames={}, cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
