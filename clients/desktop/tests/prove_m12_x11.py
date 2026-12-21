#!/usr/bin/env python3
"""Prove M12 drawing and chrome against private X11 and easld. Save PNGs and receipt.json."""

import argparse
from contextlib import ExitStack, contextmanager
import json
import math
import os
from pathlib import Path
import re
import signal
import sys
import threading
import time

sys.dont_write_bytecode = True

from PIL import Image, ImageChops, ImageFilter

import prove_m10_x11 as m10
import prove_m11_x11 as m11
from prove_m8_x11 import visible_state
from prove_x11 import (
    COLORS, SIGNALS, LiveWire, Window, identical, interrupts, isolate, match, owned_terminal_board,
    quiet, record, require, rpc, scrimmed, sha256, software_display, until,
)

TOOLS = ("Select", "Move", "Rectangle", "Ellipse", "Arrow", "Text", "Draw")
PALETTE = (None, "grey", "blue", "green", "orange", "red", "violet")
SWATCH_RGB = ((237, 237, 237), (152, 152, 157), (10, 132, 255), (50, 215, 75),
              (255, 159, 10), (255, 69, 58), (191, 90, 242))
FILL = "Fill"
EMPTY_LINES = ("no terminal on this board", "no terminals")
NOTICE_WIDTHS = (360, 480, 660, 960)
REFUSED_SNAPSHOT = "Private host refused this snapshot."
STROKE_FAILURE = "Stroke not saved."


class ReplyDelay(LiveWire):
    """Hold real create replies in order, or make the private host refuse one requested stroke."""

    def __init__(self, path, upstream):
        super().__init__(path, upstream)
        self.delay = 0
        self.arrived = threading.Event()
        self.release_preview = threading.Event()
        self.creates = set()
        self.timings = []
        self.refuse_stroke_in = 0
        self.refuse_reads = False
        self.reads = set()

    def relay(self, client, upstream):
        refused = None

        def request(payload):
            nonlocal refused
            if self.refuse_reads and payload["method"] == "board.get":
                self.reads.add(payload["id"])
            if payload["method"] == "object.create":
                self.creates.add(payload["id"])
                if self.refuse_stroke_in:
                    require(payload["params"]["props"]["kind"] == "ink", "fixture can only refuse a stroke")
                    self.refuse_stroke_in -= 1
                    if not self.refuse_stroke_in:
                        refused = dict(payload, params=dict(payload["params"], type="invalid-proof-shape"))

        class Sender:
            fileno, recv = upstream.fileno, upstream.recv

            def sendall(self, line):
                nonlocal refused
                if refused is not None:
                    line = json.dumps(refused).encode() + b"\n"
                    refused = None
                upstream.sendall(line)

        super().relay(client, Sender(), before_request=request)

    def deliver(self, client, line, kind, payload):
        if kind == "reply" and payload["id"] in self.reads:
            self.reads.remove(payload["id"])
            payload = dict(id=payload["id"], ok=False, error=dict(code="conflict", message=REFUSED_SNAPSHOT))
            line = json.dumps(payload).encode() + b"\n"
        if kind != "reply" or payload["id"] not in self.creates:
            super().deliver(client, line, kind, payload)
            return
        self.creates.remove(payload["id"])
        arrived = time.monotonic()
        delay = self.delay
        if delay is None:
            self.arrived.set()
            require(self.release_preview.wait(10), "proof did not release the stored stroke's reply")
        elif delay:
            time.sleep(delay)
        forwarded = time.monotonic()
        super().deliver(client, line, kind, payload)
        self.timings.append((payload["id"], (forwarded - arrived) * 1000, forwarded))


class Replay(m11.Replay):
    def quiet(self):
        quiet(self.window.process)

    def toolbar_point(self, control, scale=100):
        win = self.window
        unit = scale / 100
        button, padding, gap = 24 * unit, 5, 6
        controls = TOOLS + PALETTE + (FILL,)
        wide = len(controls) * button + 2 * gap + 2 * padding
        if wide <= win.width - 24:
            i = controls.index(control)
            x = (win.width - wide) / 2 + padding + (i + .5) * button
            x += gap * ((i >= len(TOOLS)) + (control == FILL))
            return round(x), round(12 + padding + button / 2)
        if control in TOOLS:
            return round(win.width / 2 + (TOOLS.index(control) - 3) * button), round(12 + padding + button / 2)
        row = PALETTE + (FILL,)
        x = (win.width - len(row) * button - gap) / 2 + (row.index(control) + .5) * button
        return round(x + (gap if control == FILL else 0)), round(12 + padding + button * 1.5 + 2)

    def toolbar(self, control, scale=100):
        point = self.toolbar_point(control, scale)
        self.click(*point)
        self.move((6, 125))
        self.quiet()
        if control in TOOLS:
            x, y = point
            self.wait(f"{control} toolbar button is active", lambda: require(
                match(self.window.capture().getpixel((x - round(9 * scale / 100), y)), "focus"),
                f"{control} button at {point} did not light up"))

    def resize_for_drawing(self):
        win = self.window
        win.xdo("windowmove", win.id, 0, 0, "windowsize", "--sync", win.id, 1200, 860)
        win.width, win.height, win.canvas_height = 1200, 860, 816
        self.quiet()

    def world(self, point):
        zoom, x, y = self.camera
        return [(point[0] - x) / zoom, (point[1] - y) / zoom]

    def stroke_screen(self, obj):
        zoom, x, y = self.camera
        frame = obj["frame"]
        return [(x + (frame["x"] + px) * zoom, y + (frame["y"] + py) * zoom)
                for px, py in obj["props"]["points"]]

    def ink_after(self, before, count):
        def check():
            new = [row for id, row in self.objects().items() if id not in before]
            require(len(new) == count and all(row["type"] == "shape" and row["props"].get("kind") == "ink"
                                              for row in new), f"expected {count} new strokes, got {len(new)} objects")
            return sorted(new, key=lambda row: row["z"])

        return self.wait(f"{count} strokes persisted", check)

    def copy_ids(self, expected):
        self.set_clip("Waiting for selected object IDs")
        self.menu_command("Board", "Copy Object ID", 100)

        def check():
            got = self.clip().splitlines()
            require(sorted(got) == sorted(expected), f"selection: expected {sorted(expected)}, got {got}")
            return got

        return self.wait("selected object IDs", check)


def style_props(props, color, fill=None):
    return dict(props, **({"color": color} if color is not None else {}),
                **({"fill": fill} if fill is not None else {}))


def toolbar_absence(image):
    area = (image.width // 2 - 80, 12, image.width // 2 + 80, 22)
    require(all(match(pixel, "background") for pixel in image.crop(area).getdata()),
            "toolbar still covers the top of the canvas")
    return dict(uncovered=area)


def toolbar_presence(image):
    require(not match(image.getpixel((image.width // 2, 16)), "background"), "live toolbar did not paint")
    return dict(visible=True)


def read_only_toolbar(image):
    x = image.width // 2
    require(image.getpixel((x - 9, 29)) == (46, 46, 46), "read-only toolbar has no active Select button")
    require(all(match(image.getpixel((x + offset, 29)), "background") for offset in (-40, 40)),
            "read-only toolbar exposes editing tools")
    return dict(editing_tools=False, select=True)


def target_button(image, crop):
    left, top, right, bottom = crop
    pixels = image.load()
    hits = [(x, y) for x in range(max(left, right - 185), right) for y in range(top, bottom)
            if (rgb := pixels[x, y])[0] >= 180 and rgb[0] - rgb[1] >= 50]
    require(hits, "No target button did not paint a red border")
    xs, ys = zip(*hits)
    return min(xs), min(ys), max(xs) + 1, max(ys) + 1


def palette_pixels(proof, image):
    colors = tuple(image.getpixel(proof.toolbar_point(color)) for color in PALETTE)
    require(colors == SWATCH_RGB, f"toolbar palette differs from the default-grey-blue-green-orange-red-violet order: {colors}")
    return dict(swatches=list(zip(PALETTE, colors)))


def fill_pixels(proof, image, fill):
    x, y = proof.toolbar_point(FILL)
    cells = tuple(image.getpixel((x + dx, y)) for dx in (-2, 2))
    off, on = (16, 16, 16), (163, 163, 163)
    expected = {None: (off, off), "semi": (on, off), "solid": (on, on)}
    require(cells == expected[fill], f"Fill icon for {fill} did not paint the expected interior: {cells}")
    return dict(fill=fill, fill_icon_pixels=cells)


def prove_fast_fill(proof):
    win = proof.window
    for delay in (80, 250):
        for clicks, fill in ((2, "solid"), (3, None)):
            proof.wait("Fill starts at None", lambda: fill_pixels(proof, win.capture(), None))
            x, y = proof.toolbar_point(FILL)
            win.xdo("mousemove", "--window", win.id, x, y, "sleep", ".6",
                    "click", "--repeat", clicks, "--delay", delay, 1)
            proof.move((6, 125))
            proof.quiet()
            proof.shot(f"sf1-fill-{clicks}-clicks-{delay}ms",
                       lambda im: dict(fill_pixels(proof, im, fill), clicks=clicks, gap_ms=delay))
            if fill == "solid":
                win.xdo("sleep", ".6")
                proof.toolbar(FILL)


def prove_styles(proof, launch):
    note = proof.create("note", (0, 0, 210, 118), title="Unstyled note", markdown="Keep this note unchanged.")
    created = {}

    with launch("m12-styles"):
        proof.home()
        proof.shot("toolbar-fresh-default", lambda im: dict(palette_pixels(proof, im), **fill_pixels(proof, im, None)))
        prove_fast_fill(proof)
        proof.toolbar("Move")
        original = proof.objects()[note]["frame"]
        x, y, w, h = proof.rect(note)
        a = round(x + w / 2), round(y + h / 2)
        proof.drag_path((a, (a[0] + 25, a[1] + 17)))
        def moved():
            frame = proof.objects()[note]["frame"]
            z = proof.camera[0]
            dx, dy = ((frame[key] - original[key]) * z for key in ("x", "y"))
            require(math.dist((dx, dy), (25, 17)) <= 1, f"note moved by {(dx, dy)} px")

        proof.wait("Move button moves the private note", moved)
        proof.press("ctrl+z")
        proof.wait("Move undo", lambda: require(proof.objects()[note]["frame"] == original, "note did not move back"))
        proof.quiet()

        cases = (
            ("rect-default", "Rectangle", "shape", None, False, None, ((105, 142), (236, 205))),
            ("rect-grey-tint", "Rectangle", "shape", "grey", True, "semi", ((288, 142), (417, 205))),
            ("ellipse-blue-solid", "Ellipse", "shape", "blue", True, "solid", ((490, 142), (620, 205))),
            ("ellipse-green-none", "Ellipse", "shape", "green", True, None, ((692, 142), (824, 205))),
            ("arrow-orange", "Arrow", "arrow", "orange", False, None, ((102, 407), (254, 469))),
            ("text-red", "Text", "shape", "red", False, None, ((338, 407),)),
            ("stroke-violet", "Draw", "shape", "violet", False, None, ((650, 412), (694, 456), (742, 416), (805, 441))),
        )
        for label, tool, kind, color, cycle, fill, points in cases:
            before = proof.objects()
            proof.toolbar(tool)
            proof.toolbar(color)
            if cycle:
                proof.toolbar(FILL)
            proof.shot(f"toolbar-{label}-armed", lambda im: fill_pixels(proof, im, fill))
            if tool == "Text":
                proof.click(*points[0])
                proof.wait("Text opens the editor", lambda: require(scrimmed(proof.window, proof.window.capture()),
                                                                    "Text editor is closed"))
                proof.type("Room label")
                proof.press("ctrl+Return")
            else:
                proof.drag_path(points)
            obj = proof.one_new(before, kind)
            created[label] = obj["id"]
            props = obj["props"]
            if tool == "Arrow":
                for key, at in zip(("from", "to"), points):
                    require(math.dist(props[key]["point"], proof.world(at)) <= .05,
                            f"{key} does not meet the pointer: {props[key]}")
                body = {"from": props["from"], "to": props["to"], "route": "straight"}
            elif tool == "Text":
                body = dict(kind="text", text="Room label")
            elif tool == "Draw":
                body = dict(kind="ink", points=props["points"])
                assert_order(proof, [obj], [points[0]])
            else:
                body = dict(kind="rect" if tool == "Rectangle" else "ellipse")
            wanted = style_props(body, color, fill)
            require(props == wanted, f"{label}: expected {wanted}, got {props}")
            proof.evidence(label, id=obj["id"], props=props)
            proof.quiet()

        proof.toolbar("Select")
        proof.drag_path(((65, 106), (872, 524)))
        before = visible_state(proof.objects())
        proof.copy_ids(set(created.values()) | {note})
        proof.shot("mixed-drawings-and-note-selected")

        def restyle(control, update, label):
            prior = visible_state(proof.objects())
            desired = {id: dict(row, props=update(row["props"])) if id in created.values() else row
                       for id, row in prior.items()}
            proof.toolbar(control)
            proof.state_is(desired, label)
            proof.quiet()
            proof.shot(label)
            return desired

        colored = restyle("blue", lambda props: dict(props, color="blue"), "mixed-color-blue")
        proof.press("ctrl+z")
        proof.state_is(before, "one Undo restores the whole mixed color change")
        proof.quiet()
        proof.shot("mixed-color-undone")
        proof.press("ctrl+shift+z")
        proof.state_is(colored, "one Redo restores the whole mixed color change")
        proof.quiet()
        proof.shot("mixed-color-redone")
        tinted = restyle(FILL, lambda props: dict(props, fill="semi") if props.get("kind") in ("rect", "ellipse")
                         else props, "mixed-fill-tint")
        proof.press("ctrl+z")
        proof.state_is(colored, "one Undo restores the prior mixed fills")
        proof.quiet()
        proof.press("ctrl+shift+z")
        proof.state_is(tinted, "one Redo restores the unified fill")
        proof.quiet()
        persisted = restyle(None, lambda props: {k: v for k, v in props.items() if k != "color"}, "mixed-color-default")
        proof.toolbar("Draw")
        proof.drag_path(((64, 500), (92, 510), (120, 498)))
        proof.ink_after(persisted, 1)
        proof.quiet()
        with_ink = visible_state(proof.objects())
        for key, states in (("ctrl+z", (persisted, tinted)), ("ctrl+shift+z", (persisted, with_ink))):
            for state in states:
                proof.press(key)
                proof.state_is(state, "ink and restyle replay interleave in order")
                proof.quiet()
        proof.press("ctrl+z")
        proof.state_is(persisted, "remove the extra ink used to verify replay order")
        proof.quiet()
        proof.evidence("mixed-restyle", objects=persisted, non_drawing_note=note, interleaved_ink_undo_redo=True)
        proof.press("Escape")
        proof.move((7, 140))
        proof.shot("toolbar-before-hide", toolbar_presence)
        proof.press("ctrl+alt+y")
        proof.shot("toolbar-hidden-with-board-chrome", toolbar_absence)
        proof.press("Escape")
        proof.shot("toolbar-restored", toolbar_presence)

    with launch("m12-style-relaunch"):
        proof.home()
        proof.state_is(persisted, "restyled drawings survived a viewer relaunch")
        proof.shot("relaunched-restyled-drawings")
    return proof.call("board.get")


def wave_args(win, start, strokes, gap=None):
    move = ("mousemove", "--window", win.id)
    args, starts = [], []
    for i in range(strokes):
        x, y = start[0] + 46 * i, start[1]
        starts.append((x, y))
        args += [*move, x, y, "mousedown", 1]
        if gap is None:
            args += [*move, x + 12, y + 8, *move, x + 24, y, "mouseup", 1]
        else:
            args += ["sleep", .03, *move, x + 10, y + 8, "sleep", .03, *move, x + 22, y - 2,
                     "sleep", .03, *move, x + 30, y + 8, "sleep", .02, "mouseup", 1]
            if i + 1 < strokes:
                args += ["sleep", gap]
    return args, starts


def assert_order(proof, strokes, starts):
    observed = [proof.stroke_screen(row)[0] for row in strokes]
    require(len(observed) == len(starts) and all(math.dist(a, b) <= 2 for a, b in zip(observed, starts)),
            f"stored stroke order or starts differ: wanted {starts}, got {observed}")
    return [row["id"] for row in strokes]


def deviation(point, polyline):
    px, py = point
    best = math.inf
    for (ax, ay), (bx, by) in zip(polyline, polyline[1:]):
        dx, dy = bx - ax, by - ay
        length2 = dx * dx + dy * dy
        t = max(0, min(1, ((px - ax) * dx + (py - ay) * dy) / length2)) if length2 else 0
        best = min(best, (px - ax - t * dx) ** 2 + (py - ay - t * dy) ** 2)
    return math.sqrt(best)


def painted(image, blank, samples):
    for x, y in samples:
        area = (x - 3, y - 3, x + 4, y + 4)
        require(not identical(image.crop(area), blank.crop(area)), f"ink did not paint near {(x, y)}")


def no_selection(image, area):
    require(not any(match(pixel, "selected") for pixel in image.crop(area).getdata()),
            f"new ink showed a selection frame in {area}")
    return dict(no_selection_frame=True, checked_region=area)


def prove_direct_ink(proof):
    win = proof.window
    proof.resize_for_drawing()
    proof.home()
    proof.toolbar("Draw")
    before = proof.objects()
    args, starts = wave_args(win, (390, 578), 6)
    win.xdo(*args)
    rapid = proof.ink_after(before, 6)
    ids = assert_order(proof, rapid, starts)
    proof.shot("direct-six-strokes-zero-pen-up-gap", lambda im: no_selection(im, (380, 560, 660, 600)))
    proof.evidence("direct-0ms", strokes=ids, stored=6)

    teeth = []
    for i in range(100):
        x, y = 195 + 8 * i, 97 + (20 if i % 2 else 0)
        if teeth:
            teeth.append(((teeth[-1][0] + x) // 2, (teeth[-1][1] + y) // 2))
        teeth.append((x, y))
    path = []
    for lane in range(4):
        row = [(x, y + 30 * lane) for x, y in teeth]
        path.extend(row if lane % 2 == 0 else reversed(row))
    path_length = sum(map(math.dist, path, path[1:]))
    before = proof.objects()
    blank = win.capture()
    proof.drag_path(path[:1], finish=False)

    def moves(points):
        for i in range(0, len(points), 150):
            win.xdo(*(arg for x, y in points[i:i + 150] for arg in
                      ("mousemove", "--window", win.id, x, y, "sleep", ".004")))

    try:
        midpoint = len(path) // 2
        moves(path[1:midpoint])

        def preview(im):
            painted(im, blank, path[12:midpoint - 8:31])
            require(proof.objects() == before, "pen-down preview already sent an edit")
            return dict(pointer_positions=midpoint, before_pen_up=True)

        proof.shot("zigzag-mid-preview", preview)
        moves(path[midpoint:])
    finally:
        win.xdo("mouseup", 1)
    obj, = proof.ink_after(before, 1)
    stored = proof.stroke_screen(obj)
    deviations = [deviation(p, stored) for p in path]
    stats = dict(id=obj["id"], length_px=round(path_length, 2), pointer_positions=len(path),
                 stored_points=len(stored), max_px=max(deviations), mean_px=sum(deviations) / len(deviations),
                 camera=proof.camera)
    proof.evidence("zigzag-deviation", **stats)

    def committed(im):
        painted(im, blank, path[::29])
        return stats

    proof.shot("zigzag-committed", committed)
    require(stats["max_px"] <= 2.5 and stats["mean_px"] <= 1, f"stored zigzag misses the pointer path: {stats}")

    proof.press("2")
    footer = (96, win.canvas_height + 3, 420, win.height - 2)
    proof.shot("n2-25-percent-zoom", lambda im: dict(zoom=m11.words(im, footer, "25")))
    proof.toolbar("blue")
    points = ((245, 510), (271, 510), (304, 510), (335, 510))
    before = proof.objects()
    proof.drag_path(points)
    obj, = proof.ink_after(before, 1)
    proof.quiet()
    x, y = 290, 510
    blue = lambda pixel: max(pixel[2] - pixel[0], 0) / 245

    def width(im, y):
        return sum(blue(im.getpixel((x, row))) for row in range(y - 4, y + 5))

    rest = win.capture()
    resting = width(rest, y)
    require(resting >= 1.2, f"resting ink covers only {resting:.2f}px")
    rest.save(proof.box.out / "n2-resting-ink-at-25-percent.png")
    proof.toolbar("Move")
    proof.drag_path(((x, y), (x, y + 65)), finish=False)
    try:
        def moving(im):
            dragged = width(im, y + 65)
            require(dragged >= 1.2 and abs(dragged - resting) <= .35,
                    f"ink width changes on drag at 25%: {resting:.2f}px -> {dragged:.2f}px")
            return dict(rest_px=resting, drag_px=dragged, id=obj["id"])

        proof.shot("n2-dragged-ink-at-25-percent", moving)
    finally:
        win.xdo("mouseup", 1)


def prove_delayed_ink(proof, wire):
    win = proof.window
    proof.resize_for_drawing()
    proof.home()
    proof.toolbar("Draw")
    for row, (ms, gap_ms) in enumerate((ms, gap) for ms in (150, 300) for gap in (80, 200)):
        offset = len(wire.records())
        timing_offset = len(wire.timings)
        before = proof.objects()
        wire.delay = ms / 1000
        args, starts = wave_args(win, (410, 535 + 24 * row), 5, gap_ms / 1000)
        win.xdo(*args)
        strokes = proof.ink_after(before, 5)
        ids = assert_order(proof, strokes, starts)

        def delivered():
            trace = wire.records()[offset:]
            requests = [p["id"] for _, k, p in trace if k == "request" and p["method"] == "object.create"]
            replies = [p for _, k, p in trace if k == "reply" and p["id"] in requests]
            require(len(requests) == 5 and [p["id"] for p in replies] == requests and all(p["ok"] for p in replies),
                    f"create/reply order differs: {requests}, {replies}")
            durations = [duration for _, duration, _ in wire.timings[timing_offset:]]
            require(len(durations) == 5, f"wrong count of held replies: {durations}")
            require(all(duration >= ms - 1 for duration in durations), f"host replies were not delayed {ms}ms: {durations}")
            require([p["result"]["object"]["id"] for p in replies] == ids, "reply order differs from board order")
            return durations

        durations = proof.wait("five delayed host replies delivered", delivered)
        name = f"delayed-reply-{ms}ms-gap-{gap_ms}ms"
        proof.evidence(name, strokes=ids, stored=5, reply_hold_ms=durations)
        proof.shot(name, lambda im: no_selection(im, (397, 520, 650, 630)))

    before = proof.objects()
    blank = win.capture()
    first = ((770, 555), (804, 584), (844, 554))
    second = ((908, 555), (942, 584), (982, 554))
    wire.delay = None
    try:
        proof.drag_path(first)
        require(wire.arrived.wait(3), "host's successful create reply never reached the relay")
        first_stroke, = proof.ink_after(before, 1)
        proof.drag_path(second)

        def pending(im):
            require(proof.objects().keys() == before.keys() | {first_stroke["id"]},
                    "second stroke reached the host before release of the first reply")
            painted(im, blank, first + second)
            no_selection(im, (750, 541, 1000, 603))
            return dict(host_stored=1, previews_visible=2, no_selection_frame=True)

        proof.shot("delayed-reply-pen-up-previews-no-selection", pending)
    finally:
        wire.delay = 0
        wire.release_preview.set()
    both = proof.ink_after(before, 2)
    proof.wait("queued reply delivered", lambda: require(
        sum(k == "reply" and p.get("result", {}).get("object", {}).get("id") == both[-1]["id"]
            for _, k, p in wire.records()) == 1, "no reply for the second pending stroke"))
    proof.evidence("pending-ink-reconciled-in-order", strokes=assert_order(proof, both, [first[0], second[0]]))


def prove_stroke_notice(proof, wire, note):
    win = proof.window
    before = proof.objects()
    offset = len(wire.records())
    points = ((1030, 552), (1070, 581), (1120, 551))
    area = (1018, 541, 1133, 593)
    blank = win.capture().crop(area)
    footer = (277, win.canvas_height + 24, win.width - 8, win.height)
    wire.refuse_stroke_in = 1
    proof.drag_path(points)

    def failure(im):
        bounds = m11.words(im, footer, STROKE_FAILURE)
        require(proof.objects() == before and identical(im.crop(area), blank),
                "the refused stroke survived on the board or in the preview")
        require(any(kind == "reply" and p["ok"] is False for _, kind, p in wire.records()[offset:]),
                "the private host did not refuse the stroke")
        return dict(notice=STROKE_FAILURE, bounds=bounds)

    proof.shot("sf3-refused-stroke-notice", failure)
    proof.toolbar("Move")
    x, y, w, h = proof.rect(note)
    a = round(x + w / 2), round(y + h / 2)
    proof.drag_path((a, (a[0] + 25, a[1] + 17)))
    proof.wait("move succeeds after stroke refusal", lambda: require(
        proof.objects()[note]["frame"] != before[note]["frame"], "note did not move"))

    def outcome(im, expected):
        lines = list(m10.text_lines(im, footer))
        text = m11.normalized(" ".join(line for line, _ in lines))
        require(m11.normalized(STROKE_FAILURE) not in text, f"stale stroke failure hid the footer: {lines!r}")
        return dict(hint=m11.words(im, footer, expected, lines=lines), text=text)

    proof.shot("sf3-move-hint-after-refusal", lambda im: outcome(im, "Move Esc Moved"))
    proof.press("ctrl+z")
    proof.wait("undo succeeds after stroke refusal", lambda: require(
        proof.objects()[note]["frame"] == before[note]["frame"], "undo did not restore note position"))
    proof.shot("sf3-undo-hint-after-refusal", lambda im: outcome(im, "Move Esc Undone"))


def prove_stroke_notice_order(proof, wire, note, rect):
    win = proof.window
    footer = (277, win.canvas_height + 24, win.width - 8, win.height)
    status = (12, win.canvas_height + 3, win.width - 12, win.canvas_height + 25)
    x, y, w, h = proof.rect(rect)
    edge = round(x + 2), round(y + h / 2)
    center = round(x + w / 2), round(y + h / 2)
    move = ("mousemove", "--window", win.id)

    for delay in (.6, 1.0):
        proof.press("v", "Escape")
        proof.toolbar("Draw")
        before, offset = proof.objects(), len(wire.records())
        timing_offset = len(wire.timings)
        wire.delay, wire.refuse_stroke_in = delay, 2
        args, starts = wave_args(win, (60, round(635 + delay * 70)), 2, .04)
        win.xdo(*args, "key", "v", "sleep", .05, *move, *edge, "click", "--delay", 10, 1, "sleep", .05,
                *move, *proof.toolbar_point("blue"), "sleep", .05, "click", "--delay", 10, 1, *move, 8, 300)
        acted = time.monotonic()

        def rested(im):
            pending, replies = {}, []
            for connection, kind, payload in wire.records()[offset:]:
                if kind == "request":
                    pending[connection, payload["id"]] = payload["method"]
                elif kind == "reply":
                    method = pending.pop((connection, payload["id"]), None)
                    if method in ("object.create", "object.batch"):
                        replies.append((method, payload["ok"]))
            require(replies == [("object.create", True), ("object.create", False), ("object.batch", True)],
                    f"unexpected write results: {replies}")
            held = wire.timings[timing_offset:]
            require(len(held) == 2 and all(ms >= delay * 1000 - 1 for _, ms, _ in held),
                    f"expected two replies held for {delay}s: {held}")
            lead_ms = (held[0][2] - acted) * 1000
            require(lead_ms > 0, f"restyle was not queued before the first reply: lead {lead_ms:.1f}ms")
            saved, = proof.ink_after(before, 1)
            assert_order(proof, [saved], starts[:1])
            require(proof.objects()[rect]["props"].get("color") == "blue", "queued restyle did not turn rectangle blue")
            cx, cy = center
            r, g, b = im.getpixel((cx, cy))
            require(r < 70 and g > 95 and b > 170,
                    "rectangle is blue on the host but not yet painted blue")
            return dict(saved=1, wanted=2, color="blue", ordered_replies=replies, lead_ms=lead_ms,
                        reply_hold_ms=[duration for _, duration, _ in held],
                        notice=m11.words(im, footer, STROKE_FAILURE))

        proof.shot(f"fix2-sf1-refused-then-queued-restyle-{int(delay * 1000)}ms", rested)
        wire.delay = 0
        proof.press("ctrl+z")
        proof.wait("undo restores default rectangle color", lambda: require(
            proof.objects()[rect]["props"].get("color") is None, "rectangle is still blue"))

    for label, id, click in (("note", note, lambda: proof.click_tile(note, header=True)),
                             ("rectangle", rect, lambda: proof.click(*edge))):
        proof.press("v", "Escape")
        proof.toolbar("Draw")
        wire.refuse_stroke_in = 1
        proof.drag_path(((1030, 635), (1070, 657), (1120, 631)))
        proof.shot(f"fix2-sf2-{label}-refused", lambda im: dict(notice=m11.words(im, footer, STROKE_FAILURE)))
        proof.press("v")
        proof.shot(f"fix2-sf2-{label}-tool-key", lambda im: dict(notice=m11.words(im, footer, STROKE_FAILURE)))
        proof.press("Escape")
        proof.shot(f"fix2-sf2-{label}-escape", lambda im: dict(notice=m11.words(im, footer, STROKE_FAILURE)))
        click()

        def selected(im):
            lines = list(m10.text_lines(im, footer))
            require(all(m11.normalized(STROKE_FAILURE) not in m11.normalized(text) for text, _ in lines),
                    f"a plain {label} click left the old stroke failure: {lines}")
            return dict(selection=m11.words(im, status, "Selected:"), notice=None)

        proof.shot(f"fix2-sf2-single-click-{label}", selected)
        proof.copy_ids({id})

    proof.toolbar("Draw")
    (_, tab_right), = proof.tab_ready(1, 0)
    before = proof.objects()
    wire.gate_next_reply("object.create")
    win.xdo(*wave_args(win, (60, 629), 4, .04)[0])
    proof.ink_after(before, 1)
    proof.click(tab_right - 8, win.canvas_height + 16)
    proof.shot("fix2-sf2-real-queued-drop", lambda im: dict(
        saved=len(proof.ink_after(before, 1)), notice=m11.words(im, footer, "Queued strokes not saved.")))


def prove_lasso(proof, launch):
    left = proof.create("note", (0, 110, 110, 85), title="Sweep left")
    right = proof.create("note", (185, 110, 110, 85), title="Sweep right")
    other = proof.create("note", (95, -20, 110, 72), title="Do not select")
    with launch("m12-lasso"):
        proof.home()
        proof.menu_command("View", m11.LASSO, 100)
        proof.click_tile(other, header=True)
        x, y, w, h = proof.rect(left)
        rx, _, rw, _ = proof.rect(right)
        at = round(y + h / 2)
        points = ((round(x - 32), at), (round(x + w / 2), at + 1), (round(rx + rw / 2), at + 1),
                  (round(rx + rw + 34), at + 2))
        proof.drag_path(points)
        proof.shot("n6-two-pixel-tall-lasso")
        got = proof.copy_ids({left, right})
        proof.drag_path(((35, 140), (37, 168)))
        proof.copy_ids({left, right})
        vertical = ((round(x + w / 2), round(y - 20)), (round(x + w / 2) + 2, round(y + h + 20)))
        proof.drag_path(vertical)
        proof.copy_ids({left})
        proof.shot("n6-two-pixel-wide-lasso")
        proof.evidence("N6 slender lasso", height_px=2, points=points, actual_ids=got,
                       excluded=other, vertical=vertical, empty_sweep_kept_selection=True)
        for label, points in (
            ("jitter", ((35, 140), (37, 141))),
            ("six-px", ((35, 140), (41, 140))),
            ("out-and-back", ((35, 140), (39, 140), (35, 140))),
            ("wobble", ((35, 140), (36, 141), (34, 141), (34, 139), (37, 139), (35, 140))),
        ):
            proof.click_tile(left, header=True)
            proof.wait("lasso clear starts with a selected note", lambda: proof.selected(proof.window.capture()))
            proof.drag_path(points)
            proof.shot(f"sf4-lasso-{label}-clears-selection", lambda im: no_selection(
                im, (round(x - 4), round(y - 4), round(x + w + 4), round(y + h + 4))))


def prove_scroll_cue(proof):
    win = proof.window
    menu = proof.menu_command("View", "Go to Next Needs-You", 150, click=False)
    left, top, right, bottom = menu["menu"]

    def thumbs(image):
        found = {}
        for x in range(right - 10, right - 1):
            ys = [y for y in range(top + 9, bottom - 9) if min(image.getpixel((x, y))) >= 55]
            if 18 <= len(ys) <= (bottom - top) * .9 and ys[-1] - ys[0] + 1 <= len(ys) + 4:
                found[x] = (ys[0], ys[-1])
        return found

    def at_top(im):
        initial = thumbs(im)
        require(initial, "overflowing View menu has no visible scrollbar thumb")
        return dict(thumb=initial)

    first = proof.shot("n7-view-scroll-cue-top", at_top)
    win.xdo("mousemove", "--window", win.id, left + 45, bottom - 15, "click", "--repeat", 24, 5)

    def at_bottom(im):
        bounds = m11.words(im, (left + 5, top, right - 5, bottom - 2), "Exit Group")
        before, after = thumbs(first), thumbs(im)
        require(any(x in after and after[x][0] > y1 + 8 for x, (y1, _) in before.items()),
                f"scrollbar did not move as the final command appeared: {before}, {after}")
        return dict(last_command=bounds, thumb=after)

    proof.shot("n7-view-scroll-cue-bottom", at_bottom)
    proof.press("Escape")


def surface_box(image, crop, color):
    """Measure the flat surface without matching the same color in antialiased glyphs."""
    area = image.crop(crop)
    red, green, blue = ImageChops.difference(area, Image.new("RGB", area.size, COLORS[color])).split()
    mask = ImageChops.lighter(ImageChops.lighter(red, green), blue).point(lambda v: 255 if v == 0 else 0)
    bounds = mask.filter(ImageFilter.MinFilter(3)).getbbox()
    if bounds:
        return tuple(bounds[i] + crop[i % 2] + (-2 if i < 2 else 2) for i in range(4))
    return None


def overlap(a, b):
    if not a or not b:
        return 0
    return math.prod(max(0, min(a[i + 2], b[i + 2]) - max(a[i], b[i])) for i in (0, 1))


def prove_notices(proof, launch, config):
    capture = proof.box.scratch / "refused-board.ndjson"
    capture.write_text(json.dumps(dict(id="easl-viewer-board", ok=False,
                                      error=dict(code="unavailable", message=REFUSED_SNAPSHOT))) + "\n", encoding="utf-8")
    for failed, label, title, detail, color, levels in (
        (False, "empty", "Board is empty", "No objects to preview", "body", m10.LEVELS),
        (True, "red", "Could not read board", f"host rejected request (unavailable): {REFUSED_SNAPSHOT}",
         "error", m10.LEVELS[::-1]),
    ):
        with launch(f"m12-{label}-notice", snapshot=capture if failed else None):
            win = proof.window
            cells = {}
            for index, scale in enumerate(levels):
                if index:
                    proof.press("ctrl+alt+minus" if failed else "ctrl+alt+equal")
                    proof.preference(config, "chrome-text-size", str(scale))
                for width in NOTICE_WIDTHS:
                    proof.resize(width)
                    proof.move((5, 300))

                    def check(im):
                        crop = (0, 0, im.width, 250)
                        toolbar = surface_box(im, crop, "panel")
                        notice = surface_box(im, crop, color)
                        require((toolbar is None) == failed, f"{label}: wrong toolbar visibility: {toolbar}")
                        require(notice is not None and 12 <= notice[0] < notice[2] <= im.width - 12
                                and 12 <= notice[1] < notice[3] < crop[3],
                                f"{label}: notice does not fit on the canvas: {notice}")
                        pixels = overlap(toolbar, notice)
                        require(pixels == 0, f"{label}: toolbar {toolbar} covers {pixels} px² of notice {notice}")
                        lines = sorted(m10.text_lines(im, notice), key=lambda line: (line[1][1], line[1][0]))
                        text = " ".join(line for line, _ in lines)
                        require(m11.normalized(text) == m11.normalized(f"{title} {detail}"),
                                f"{label}: incomplete notice at {scale}% and {width}px: {lines!r}")
                        return dict(toolbar=toolbar, notice=notice, overlap_px=pixels, text=text, text_lines=lines)

                    key = f"{scale}-{width}"
                    name = f"m2-{label}-notice-{key}"
                    proof.shot(name, check)
                    cells[key] = proof.receipt["frames"][name]
            proof.evidence(f"m2-{label}-notice-layout", **cells)


def prove_short_prompt(proof, launch, config):
    with launch("m12-short-prompt"):
        win = proof.window
        proof.change_chrome(config, m10.RESET, 150, 100, key="ctrl+alt+0")
        for index, scale in enumerate(m10.LEVELS):
            if index:
                proof.change_chrome(config, m10.INCREASE, m10.LEVELS[index - 1], scale, key="ctrl+alt+equal")
            height = 340 if scale == 150 else 300
            win.xdo("windowsize", "--sync", win.id, 960, height)
            win.height, win.canvas_height = height, height - round(44 * scale / 100)
            proof.press("Home")
            proof.move((5, 200))
            proof.quiet()
            plain = win.capture()
            toolbar = surface_box(plain, (0, 0, win.width, 12 + round(24 * scale / 100) + 10), "panel")
            require(toolbar, "unfocused short window has no toolbar for the control capture")
            left, top, right, _ = toolbar
            strip = (left + 10, top, right - 10, top + 5)
            proof.press("ctrl+i")
            proof.type("Focus proof")

            def focused(im):
                dock_top = proof.view(im)
                dock = (12, dock_top, im.width - 12, win.canvas_height - 8)
                visible = identical(im.crop(strip), plain.crop(strip))
                pixels = overlap(toolbar if visible else None, dock)
                require(pixels == 0 and (scale != 115 or not visible),
                        f"undocked toolbar {toolbar} overlaps focused Prompt {dock}")
                require(visible or not any(im.getpixel(proof.toolbar_point(color, scale)) == rgb
                                           for color, rgb in zip(PALETTE[1:], SWATCH_RGB[1:])),
                        "part of the drawing toolbar is still visible with Prompt focused")
                lines = list(m10.text_lines(im, dock))
                for expected in ("Prompt", "Private shell", "Focus proof"):
                    m11.words(im, dock, expected, lines=lines)
                return dict(undocked_toolbar=toolbar, toolbar=toolbar if visible else None,
                            prompt=dock, overlap_px=pixels, text=lines)

            proof.shot(f"sf6-prompt-{scale}-960x{height}", focused)
            proof.press("ctrl+a", "BackSpace", "Escape", "Escape")


def prove_chrome(proof, launch, config):
    with launch("m12-chrome"):
        win = proof.window
        for old, new in zip(m10.LEVELS, m10.LEVELS[1:]):
            proof.change_chrome(config, m10.INCREASE, old, new, key="ctrl+alt+equal")
        for width in (360, 480, 660):
            proof.resize(width)
            footer = (8, win.canvas_height + 4, width - 8, win.height - 3)

            def live(im):
                bounds = m11.words(im, footer, "Live")
                return dict(status="Live", bounds=bounds, width=width, scale=150)

            proof.shot(f"n8-{width}-150-live-toolbar", live)
            proof.toolbar("Draw", 150)
            before = proof.objects()
            proof.drag_path(((32, 148), (52, 158), (77, 145)))
            proof.ink_after(before, 1)
            proof.toolbar("Select", 150)
            if width == 660:
                prove_scroll_cue(proof)
            proof.press("ctrl+i")
            crop = (20, 120, width - 18, win.canvas_height - 4)

            def empty_state(expected):
                def check(im):
                    lines = list(m10.text_lines(im, crop))
                    normal = " ".join(m11.normalized(text) for text, _ in lines)
                    matching = re.findall(r"\bno terminal(?: on this board|s)\b", normal)
                    require(matching == [expected], f"expected one {expected!r} line, saw {lines!r}")
                    button = target_button(im, crop)
                    heading = (crop[0], button[1] - 4, crop[2], button[3] + 4)
                    left, top, right, bottom = button
                    target_text = m11.normalized(m11.read_ink(im.crop((left + 5, top + 5, right - 5, bottom - 5))))
                    require(target_text == "no target", f"Prompt target label clipped: {target_text!r}")
                    return dict(prompt=m11.words(im, heading, "Prompt"),
                                target_text=target_text, target_button=button,
                                empty_message=expected)
                return check

            closed_label = f"n8-n9-{width}-150-prompt"
            proof.shot(closed_label, empty_state(EMPTY_LINES[0]))
            proof.click(*m10.center(proof.receipt["frames"][closed_label]["target_button"]))
            proof.shot(f"n9-{width}-150-selector-single-empty-line", empty_state(EMPTY_LINES[1]))
            proof.press("Escape", "Escape")
            proof.quiet()


def footer_status_pixels(im, scale, state):
    prefix = {"never-loaded": "board", "stale": "sta", "reconnecting": "rec"}[state]
    strip = im.crop((0, im.height - round(64 * scale / 100), im.width, im.height))
    red, _, blue = strip.split()
    amber_box = ImageChops.subtract(red, blue).point(lambda v: 255 if v >= 55 else 0).getbbox()
    require(amber_box is not None, f"no amber status text for {state}")
    left, top, right, bottom = amber_box
    row = strip.crop((0, top - 3, im.width, bottom + 3))
    control_left = im.width // 2
    control = row.crop((control_left, 0, im.width, row.height))
    grey = Image.new("L", control.size)
    grey.putdata([255 if min(p) >= 112 and max(p) - min(p) <= 6 else 0 for p in control.getdata()])
    zoom = grey.getbbox()
    require(zoom is not None, "no Zoom >100% text on the status row")
    zoom_left = control_left + zoom[0]
    pixels = max(0, right - zoom_left)
    require(pixels == 0, f"{state} status overlaps Zoom >100% by {pixels}px")
    text = m11.normalized(m11.read_ink(row.crop((0, 0, right + 2, row.height)), page=7))
    require(text.startswith(prefix) and len(re.findall(rf"\b{prefix}", text)) == 1,
            f"missing or duplicate {state} label: {text!r}")
    if state == "never-loaded":
        notice = surface_box(im, (0, 0, im.width, 250), "error")
        require(notice is not None, "the never-loaded board has no red notice")
        if im.width == 480:
            require(text == "board unavailable r retry", f"expected one complete label, saw {text!r}")
    control_text = m11.normalized(m11.read_ink(row.crop((zoom_left - 2, 0, im.width, row.height)), page=7))
    require(control_text == "zoom 100", f"Zoom >100% is not whole: {control_text!r}")
    return dict(state=state, width=im.width, scale=scale, status_x=(left, right), zoom_x=zoom_left,
                overlap_px=pixels, duplicates=0, text=text)


def prove_non_live_chrome(proof, launch, config):
    def cells(scale, state):
        for width in (360, 480):
            proof.resize(width)
            proof.move((5, 300))
            proof.shot(f"fix2-n8-{state}-{scale}-{width}", lambda im: footer_status_pixels(im, scale, state))

    for scale in (115, 130, 150):
        (config / "chrome-text-size").write_text(str(scale), encoding="utf-8")
        with ExitStack() as stack:
            wire = ReplyDelay(proof.box.home / f"footer-{scale}.sock", proof.host).start(proof.box, stack)
            with launch(f"m12-live-footer-{scale}", socket=wire.path):
                wire.refuse_reads = True
                wire.hold_downstream()
                wire.disconnect()
                cells(scale, "reconnecting")
                proof.wait("the retry link has replied", lambda: require(wire.downstream_held(), "retry has not connected"))
                wire.release_downstream()
                cells(scale, "stale")
            with launch(f"m12-never-loaded-{scale}", socket=wire.path, wait_for_board=False):
                cells(scale, "never-loaded")


def journey(box, viewer, easld, receipt, save, *, zmx):
    receipt["executables"] = {key: sha256(path) for key, path in (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    for key in ("PATH", "LD_LIBRARY_PATH", "TESSDATA_PREFIX", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    os.environ.clear()
    os.environ.update(box.env)
    config = box.home / "desktop-config"
    config.mkdir()
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        daemon, endpoint, board, namespace, _sessions = host
        x11, env = software_display(box, stack)
        env = dict(env, ZMX_DIR=str(namespace), EASL_DESKTOP_CONFIG_DIR=str(config))
        proof = Replay(box, endpoint, board, None, receipt, save)

        def new_board(name):
            root = box.scratch / name
            root.mkdir()
            proof.board = rpc(endpoint, "board.open", root=str(root))["board"]

        @contextmanager
        def launch(name, *, socket=endpoint, snapshot=None, wait_for_board=True):
            source = ("--reply", snapshot) if snapshot else ("--socket", socket)
            with box.child(name, viewer, *source, "--board", proof.board, "--no-recent", env=env) as (proc, proof.log):
                proof.window = Window(box, x11, proc)
                if snapshot is None and wait_for_board:
                    until("live board ready", proc, lambda: require("board.get loaded " in proof.log.read_text(),
                                                                     "viewer has not loaded the board"))
                proof.quiet()
                yield
                proof.window.quit()

        snapshot = prove_styles(proof, launch)
        capture = box.scratch / "style-capture.ndjson"
        capture.write_text(json.dumps(dict(id="easl-viewer-board", ok=True, result=snapshot)) + "\n", encoding="utf-8")
        with launch("m12-read-only", snapshot=capture):
            def captured(im):
                lines = list(m10.text_lines(im, (12, proof.window.canvas_height, im.width - 12, im.height)))
                require(any("capturedsnapshot" in m11.normalized(text).replace(" ", "") for text, _ in lines),
                        f"captured status missing from {lines}")
                return dict(read_only_toolbar(im), status="Captured snapshot")

            before = proof.shot("read-only-only-select", captured)
            proof.click(*proof.toolbar_point("Draw"))
            proof.press("r")
            proof.drag_path(((34, 77), (78, 96)))

            def still_captured(im):
                require(identical(im.crop((24, 48, 96, 115)), before.crop((24, 48, 96, 115))),
                        "the read-only canvas accepted drawing input")
                return captured(im)

            proof.shot("read-only-cannot-arm-drawing", still_captured)

        new_board("Direct ink")
        proof.create("note", (0, 0, 230, 140), title="Camera anchor")
        with launch("m12-direct-ink"):
            prove_direct_ink(proof)

        new_board("Delayed ink")
        anchor = proof.create("note", (0, 0, 230, 140), title="Camera anchor")
        rect = proof.call("object.create", type="shape", overlap="allow", frame=dict(x=0, y=190, w=120, h=80),
                          props=dict(kind="rect", fill="solid"))["object"]["id"]
        wire = ReplyDelay(box.home / "delay.sock", endpoint).start(box, stack)
        with launch("m12-delayed-ink", socket=wire.path):
            prove_delayed_ink(proof, wire)
            prove_stroke_notice(proof, wire, anchor)
            prove_stroke_notice_order(proof, wire, anchor, rect)

        new_board("Slender lasso")
        prove_lasso(proof, launch)
        new_board("Empty notice")
        prove_notices(proof, launch, config)
        new_board("Compact chrome")
        proof.create("note", (0, 0, 185, 125), title="Private board")
        proof.create_question(proof.board, "Review the compact footer")
        prove_chrome(proof, launch, config)
        prove_non_live_chrome(proof, launch, config)
        new_board("Short Prompt")
        proof.create("note", (0, 0, 200, 130), title="Ledger note")
        proof.create("terminal", (218, 0, 295, 160), title="Private shell")
        proof.create_question(proof.board, "Review the item")
        prove_short_prompt(proof, launch, config)
        require(daemon.poll() is None, "private host exited before cleanup")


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
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)), "M12 behavior on private X11",
               dict(ok=False, frames={}, cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
