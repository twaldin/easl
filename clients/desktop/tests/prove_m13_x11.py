#!/usr/bin/env python3
"""Prove M13 on private X11, easld and zmx. Record PNGs, XInput events and receipt.json."""

import argparse
from contextlib import ExitStack, contextmanager
import math
import os
from pathlib import Path
import re
import shutil
import signal
import socket
from statistics import median
import sys
import time

sys.dont_write_bytecode = True

from PIL import Image, ImageChops, ImageDraw

from prove_attention_x11 import AttentionWire
import prove_m10_x11 as m10
import prove_m11_x11 as m11
import prove_m12_x11 as m12
from prove_x11 import (
    SIGNALS, TERMINAL_PROMPT, THEME, TILE_HEADER, LiveWire, PerfBoard, Window, cpu_ms, go_to_state, identical, interrupts,
    isolate, load_factor, match, owned_terminal_board, owned_terminal_pid, record, require, rpc, sha256,
    software_display, terminal_damage, terminal_glyphs, until,
)

HIDE = "ctrl+alt+y"
FLASH = (191, 90, 242)
RED = (255, 69, 58)
BLUE = (10, 132, 255)
BOARD, DOT = THEME["board"], THEME["gridDot"]
GRID_WIDTHS = (1920, 2560)
LONG_AUTHOR = "Extraordinarily long reviewer agent name that keeps going past the available title space"
DROP = {"object.delete": "Pending edit outcome unknown. · Queued strokes not saved.",
        # The board tells what came of a move, which is made again if nothing did.
        "object.update": "Queued strokes not saved."}


def footer(win):
    return (322, win.canvas_height + 23, win.width - 8, win.height)


def crop_at(rect, pad=0):
    x, y, w, h = rect
    return tuple(map(round, (x - pad, y - pad, x + w + pad, y + h + pad)))


def diff_count(a, b):
    return sum(p != q for p, q in zip(a.getdata(), b.getdata()))


def tap_path(win, points, *, delay):
    move = ("mousemove", "--window", win.id)
    return [item for x, y in points for item in (*move, x, y, "sleep", delay)]


def grid_pixels(image, crop, camera):
    zoom, ox, oy = camera
    period = 40 * zoom
    while period < 16:
        period *= 2
    fraction = min(1, max(0, (period / 2 - 8) / 8)) if period > 40 * zoom else 0
    fade = fraction**2 * (3 - 2 * fraction)
    fine_gray = round(BOARD[0] + (DOT[0] - BOARD[0]) * fade)
    left, top, right, bottom = crop
    actual = image.crop(crop)
    expected = Image.new("RGB", actual.size, BOARD)
    dots = ImageDraw.Draw(expected)
    counts = {"coarse": 0, "fine": 0}
    errors = [0., 0.]
    step = period / 2 if fade else period
    for row in range(math.floor((top - 1 - oy) / step), math.ceil((bottom + 1 - oy) / step) + 1):
        for col in range(math.floor((left - 1 - ox) / step), math.ceil((right + 1 - ox) / step) + 1):
            coarse = not fade or not (row % 2 or col % 2)
            gray = DOT[0] if coarse else fine_gray
            x, y = ox + col * step, oy + row * step
            sx, sy = math.floor(x + .5), math.floor(y + .5)
            dots.rectangle((sx - 1 - left, sy - 1 - top, sx - left, sy - top), fill=(gray,) * 3)
            if left < sx < right and top < sy < bottom and gray != BOARD[0]:
                counts["coarse" if coarse else "fine"] += 1
                errors = [max(errors[0], abs(x - sx)), max(errors[1], abs(y - sy))]
    require(counts["coarse"] and (not fade or counts["fine"]), f"Empty lattice sample at {camera}: {counts}")
    mismatch = ImageChops.difference(actual, expected).getbbox()
    require(mismatch is None, f"Grid differs from exact snapped 2x2 dots at {camera} in {crop}: {mismatch}")
    require(max(errors) <= .5, f"Grid is more than half a pixel from its ideal centers at {camera}: {errors}")
    return dict(camera=camera, window_width_px=image.width, period_px=period, fine_opacity=fade,
                verified_dots=counts, crop=crop, max_ideal_center_error_px=errors,
                drift_from_exact_snapped_locations_px_per_1000px="0.000")


def prove_grid(proof):
    win = proof.window
    card, = proof.objects()
    for width in GRID_WIDTHS:
        win.xdo("windowmove", win.id, 0, 0, "windowsize", "--sync", win.id, width, 700)
        geometry = win.xdo("getwindowgeometry", "--shell", win.id)
        win.width, win.height = (int(re.search(rb"^" + key + rb"=(\d+)$", geometry, re.M)[1])
                                 for key in (b"WIDTH", b"HEIGHT"))
        require((win.width, win.height) == (width, 700), f"Xvfb did not provide a {width}×700 window")
        win.canvas_height = win.height - 44
        proof.home()
        camera = proof.camera
        viewport = PerfBoard(proof.initial.values())
        # Below the toolbar's shadow.
        crop = (4, 110, width - 4, 250)

        def lattice(label):
            return proof.shot(f"grid-{width}-{label}", lambda im: grid_pixels(im, crop, camera))

        for key, label in (("1", "10"), ("2", "25"), ("3", "50"), ("4", "100"), ("2", "25-return")):
            proof.press(key)
            camera = viewport.after(win, camera, key)
            lattice(label)
            if label == "25":
                win.drag((50, 210), (117, 241))
                camera = viewport.after(win, camera, (67, 31))
                lattice("panned-25")

        proof.home()
        zoom_toggle = (width - 44, win.canvas_height + 12)
        proof.click(*zoom_toggle)
        win.drag((50, 210), (87, 239))
        camera = viewport.after(win, proof.camera, (37, 29))
        cx, cy = width / 2, win.canvas_height / 2
        for step, level in enumerate((1.1, 1.25, 1.5, 1.75, 2, 3), 1):
            proof.press("equal")
            zoom, ox, oy = camera
            camera = level, cx + (ox - cx) * level / zoom, cy + (oy - cy) * level / zoom
            lattice(f"expanded-{step}-{camera[0] * 100:.0f}")

        proof.home()
        proof.click(*zoom_toggle)
        win.drag((50, 210), (87, 243))
        proof.move((5, 55))
        camera = proof.camera = viewport.after(win, proof.camera, (37, 33))
        tile = crop_at(proof.rect(card), 4)
        shown = lattice("before-hide")

        def same_scene(im):
            require(identical(im.crop(tile), shown.crop(tile)), "Hide Board Chrome moved or repainted the tile")
            require(identical(im.crop(crop), shown.crop(crop)), "Hide Board Chrome changed the board's dot grid")
            return dict(tile_crop=tile, unchanged_grid_crop=crop, camera=camera)

        proof.press(HIDE)
        proof.shot(f"grid-{width}-hidden", lambda im: dict(same_scene(im), **m12.toolbar_absence(im)))
        proof.press("Escape")
        proof.shot(f"grid-{width}-escape-restores", lambda im: dict(same_scene(im), **m12.toolbar_presence(im)))


def prove_authors(proof, config, terminal, note, group, short, sessions):
    win = proof.window
    proof.home()
    tx, ty, tw, th = proof.rect(terminal)
    body = crop_at((tx + 4, ty + TILE_HEADER + 2, tw - 8, th - TILE_HEADER - 6))
    proof.shot("author-live-pty", lambda im: dict(
        pid=owned_terminal_pid(sessions(), proof.box.home, proof.board, terminal, 1),
        glyph_pixels=terminal_glyphs(im, body, TERMINAL_PROMPT).histogram()[255]))

    x, y, w, _ = proof.rect(short)
    left, top, right, bottom = crop_at((x + 8, y + 4, w - 16, TILE_HEADER - 8))
    short_title = (left, top, left + 32, bottom)
    baseline = proof.shot("author-short-title-baseline")
    ink_right = baseline.crop(short_title).convert("L").point(lambda v: 255 if v >= 96 else 0).getbbox()
    require(ink_right is not None, "Short title N did not paint")
    mark_left = left + ink_right[2] + 6
    short_title = (left, top, mark_left, bottom)
    mark = (mark_left, top, right, bottom)
    proof.call("object.update", id=terminal, props=dict(name=LONG_AUTHOR))
    proof.home()
    author_bounds = None

    def long_mark(im):
        nonlocal author_bounds
        require(identical(im.crop(short_title), baseline.crop(short_title)), "Long author overlapped title N or its gap")
        pixels = im.crop(mark).convert("L").point(lambda v: 255 if v >= 96 else 0).getbbox()
        require(pixels is not None and pixels[2] - pixels[0] > .35 * w, "Short title N still caps the author at 35%")
        author_bounds = tuple(v + mark[i % 2] for i, v in enumerate(pixels))
        lines = list(m10.text_lines(im, mark))
        m11.words(im, mark, "by Extraordinarily long", lines=lines)
        require(m11.normalized(LONG_AUTHOR) not in m11.normalized(" ".join(text for text, _ in lines)),
                "Fixture did not truncate its long author")
        return dict(title_band=short_title, author_ink=author_bounds, author_fraction=(pixels[2] - pixels[0]) / w, text=lines)

    expanded = proof.shot("author-short-title-long-name", long_mark)
    proof.move(m10.center(author_bounds))

    def full_name(im):
        box = ImageChops.difference(im, expanded).getbbox()
        require(box is not None, "No author tooltip appeared")
        lines = list(m10.text_lines(im, box))
        require(m11.normalized(LONG_AUTHOR) in m11.normalized(" ".join(text for text, _ in lines)),
                f"Tooltip did not show the full author name: {lines}")
        return dict(tooltip=box, text=lines)

    proof.shot("author-short-title-full-tooltip", full_name)
    proof.move((4, 115))
    proof.call("object.update", id=terminal, props=dict(name="Cedar"))
    proof.home()

    bands = {}
    for obj, title, height in ((note, "Authored note", 26), (group, "Authored group", 32)):
        x, y, w, _ = proof.rect(obj)
        bands[title] = crop_at((x + 4, y + 1, w - 8, height - 1))

    def marks(im, name=None):
        result = {}
        for title, box in bands.items():
            lines = list(m10.text_lines(im, box))
            m11.words(im, box, title, lines=lines)
            if name:
                m11.words(im, box, f"by {name}", lines=lines)
            absent = {"cedar", "maple"} - ({name.lower()} if name else set())
            require(not any(absent.intersection(m11.normalized(text).split()) for text, _ in lines),
                    f"stale author in {title}: {lines}")
            result[title] = dict(band=box, text=lines)
        return result

    def set_scale(old, new):
        key = m10.BIGGER if new > old else m10.SMALLER
        proof.press(key)
        win.canvas_height = win.height - round(44 * new / 100)
        proof.preference(config, "chrome-text-size", str(new))

    scale = 100
    for name, levels in (("Cedar", m10.LEVELS), ("Maple", m10.LEVELS[::-1]), (None, m10.LEVELS)):
        if name == "Maple":
            proof.call("object.update", id=terminal, props=dict(name=name))
        elif not name:
            proof.call("object.delete", id=terminal)
        for level in levels:
            if scale != level:
                set_scale(scale, level)
                scale = level
            label = f"author-{(name or 'removed').lower()}-{scale}"
            proof.shot(label, lambda im: marks(im, name))
            if name == "Cedar":
                proof.press(HIDE)
                hidden = proof.shot(f"{label}-hidden", lambda im: dict(marks(im), **m12.toolbar_absence(im)))
                proof.press("Escape")

                def restored(im):
                    require(all(not identical(im.crop(box), hidden.crop(box)) for box in bands.values()),
                            "Esc left the note or group author mark hidden")
                    return marks(im, name)

                proof.shot(f"{label}-escape", restored)
    proof.press(m10.USUAL)
    proof.preference(config, "chrome-text-size", "100")


def prove_group(proof, group, members, other):
    proof.home()
    proof.move((4, 115))
    x, y, w, _ = proof.rect(group)
    inside = crop_at(proof.rect(group))
    title = crop_at((x + 8, y + 1, w - 16, 30))
    ax, ay, aw, _ = proof.rect(members[0])
    bx, _, _, _ = proof.rect(members[1])
    gap = crop_at((ax + aw + 4, ay + 8, bx - ax - aw - 8, 84))
    ox, oy, ow, oh = proof.rect(other)
    exterior = dict(tile=crop_at((ox + 4, oy + 4, ow - 8, oh - 8)),
                    board=crop_at((x + w + 16, oy + 4, ox - x - w - 20, oh - 8)))
    plain = proof.shot("group-before-enter", lambda im: dict(title=m11.words(im, title, "Working area")))
    proof.click_tile(group, header=True)
    proof.menu_command("Object", "Enter Group", 100)
    proof.move((4, 115))
    proof.home()

    def compare(im):
        require(identical(im.crop(inside), plain.crop(inside)),
                "Entering the group changed pixels within its frame, including its title or member whitespace")
        dim_ratios = {}
        for name, box in exterior.items():
            dim, bright = im.crop(box), plain.crop(box)
            delta = ImageChops.difference(dim, bright.point(lambda v: round(v * .45)))
            error = max(hi for _, hi in delta.getextrema())
            require(error <= 1, f"Exterior {name} did not dim to 45%: max channel error {error}")
            dim_ratios[name] = dict(crop=box, max_channel_error=error)
        return dict(unchanged_group=group, frame_crop=inside, title_crop=title, whitespace_crop=gap,
                    unchanged_members=members, dimmed_object=other, exterior_multiplier=.45, exterior=dim_ratios)

    proof.shot("group-entered", compare)
    proof.press("Escape")

    def restored(im):
        require(all(identical(im.crop(box), plain.crop(box)) for box in (inside, *exterior.values())),
                "Escape did not restore the undimmed board")
        return dict(restored_crops=[inside, *exterior.values()])

    proof.shot("group-escape-undims", restored)


IDLE_WINDOW_S = 1.24


def idle_window(win, damage):
    pid = win.process.pid
    schedstat = Path(f"/proc/{pid}/schedstat")
    status = schedstat.with_name("status")

    def voluntary():
        return int(re.search(r"^voluntary_ctxt_switches:\s+(\d+)$", status.read_text(), re.M)[1])

    def sample():
        cpu, _, slices = map(int, schedstat.read_text().split())
        return cpu, slices, cpu_ms(pid)

    # Xvfb's mode has no dot clock: GPUI polls every 16 ms. Start just after a
    # poll and end midway between polls so an endpoint cannot add a whole slice.
    initial = voluntary()
    def next_yield():
        current = voluntary()
        require(current > initial, "viewer has not reached the next X11 poll")
        return current

    before_yields = until("idle X11 poll", win.process, next_yield, timeout=.5, interval=.001)
    began = time.monotonic_ns()
    before = sample()
    time.sleep(IDLE_WINDOW_S)
    after_yields = voluntary()
    cpu_ns, slices, ticks_ms = (b - a for a, b in zip(before, sample()))
    return dict(elapsed_ns=time.monotonic_ns() - began, main_cpu_ns=cpu_ns, scheduler_slices=slices,
                voluntary_slices=after_yields - before_yields, process_cpu_ms=ticks_ms, damage_events=damage())


def prove_flash(proof, kind, target, rect, jump):
    win = proof.window
    area = crop_at(rect, 9)
    x, y, w, h = rect
    pulses = []
    with terminal_damage(win, crop=area) as (damage, capture):
        damage()
        began = time.monotonic()
        jump()

        def lit():
            im = capture()
            count = sum(r >= FLASH[0] - 20 and abs(g - FLASH[1]) <= 22 and b >= FLASH[2] - 20
                        for r, g, b in im.getdata())
            require(count >= 30, f"{kind} never painted the reveal color around {target}")
            return count

        pulse_pixels = until(f"{kind} reveal painted", win.process, lit, timeout=1.3, interval=.01)
        for wait, phase in ((.15, "bright"), (1.80, "fading"), (3.15, "gone")):
            time.sleep(max(0, began + wait - time.monotonic()))
            im = capture()
            pulses.append((round(time.monotonic() - began, 3), im))
            im.save(proof.box.out / f"{kind}-highlight-{phase}-crop.png")
            win.capture().save(proof.box.out / f"{kind}-highlight-{phase}.png")
        active_redraws = damage()
        require(active_redraws > 0, "XDamage saw no redraw for the visible jump")
        after_fade = [idle_window(win, damage) for _ in range(3)]
        idle_pixels_same = identical(pulses[-1][1], capture())

        proof.press("Escape")
        proof.click(x + w / 2, y + 12)
        proof.move((5, 120))
        proof.quiet()
        settled = capture()
        selection_pixels_same = identical(settled, pulses[-1][1])
        # The ordinary selection still pays for GPUI's X11 event poll.
        damage()
        control = [idle_window(win, damage) for _ in range(3)]
    extra_cpu = median(a["main_cpu_ns"] - b["main_cpu_ns"] for a, b in zip(after_fade, control))
    # Host preemptions inflate raw schedstat slices without the viewer waking again.
    extra_slices = median(a["voluntary_slices"] - b["voluntary_slices"] for a, b in zip(after_fade, control))
    # The ordinary-selection control varies below two of the old 1 ms reporting units.
    cpu_noise_ns_exclusive = 2_000_000
    bright, fading, gone = [diff_count(im, settled) for _, im in pulses]
    deltas = [sum(sum(channels) for channels in ImageChops.difference(im, settled).getdata()) for _, im in pulses]
    inner = crop_at((x - area[0] + w * .2, y - area[1] + h * .3, w * .6, h * .5))
    normal, filled = settled.crop(inner), pulses[0][1].crop(inner)
    fill_error = max(abs(a - b) for painted, base in zip(filled.getdata(), normal.getdata())
                     for a, b in zip(painted, base))
    ring = pulses[0][1].crop((0, 0, settled.width, round(y) - area[1]))
    ring_pixels = sum(r >= FLASH[0] - 20 and abs(g - FLASH[1]) <= 22 and b >= FLASH[2] - 20
                      for r, g, b in ring.getdata())
    proof.evidence(kind, target=target, area=area, highlight_pixels=pulse_pixels, active_damage_events=active_redraws,
                   ring_pixels_above_tile=ring_pixels,
                   interior=dict(crop_relative_to_area=inner, max_channel_error=fill_error),
                   frames=[dict(seconds=when, changed_px=changed, rgb_delta=delta) for (when, _), changed, delta
                           in zip(pulses, (bright, fading, gone), deltas)],
                   idle=dict(window_seconds=IDLE_WINDOW_S, after_fade=after_fade, ordinary_selection=control,
                             median_extra_main_cpu_ns=extra_cpu, cpu_noise_ns_exclusive=cpu_noise_ns_exclusive,
                             median_extra_voluntary_scheduler_slices=extra_slices,
                             process_cpu_clock_hz=os.sysconf("SC_CLK_TCK")))
    require(not any(sample["damage_events"] for sample in (*after_fade, *control)),
            f"{kind} did not settle to zero idle damage: {after_fade}, control: {control}")
    require(extra_cpu < cpu_noise_ns_exclusive and extra_slices <= 5 * (load_factor() - 1),
            f"{kind} added idle work vs ordinary selection: {extra_cpu} ns and {extra_slices} scheduler slices")
    require(idle_pixels_same and selection_pixels_same, f"{kind} did not settle to ordinary selection pixels")
    require(ring_pixels >= 30 and fill_error <= 2,
            f"{kind} lacked its reveal ring or covered the tile: {ring_pixels} ring pixels, fill channel error {fill_error:.2f}")
    require(bright > 30 and fading > 0 and gone == 0 and 0 < deltas[1] < deltas[0],
            f"{kind} did not fade into the plain selection: {deltas}")


def prove_jumps(proof, source, target):
    win = proof.window
    proof.home()
    proof.press("slash")
    proof.type("Quartz")
    def found(im):
        state = go_to_state(win, im)
        require(state and state["rows"], "Find shows no match")
        return dict(find=state)

    proof.shot("find-result", found)
    _, _, w, h = proof.rect(target)
    require(proof.camera[0] == 1, "jump fixture does not fit at 100%")
    landed = (win.width / 2 - w / 2, win.canvas_height / 2 - h / 2, w, h)
    prove_flash(proof, "find", target, landed, lambda: proof.press("Return"))
    for kind, phrase in (("note-link", "Jump to Emerald"), ("object-link", "Jump by ID")):
        proof.press("Escape")
        proof.home()
        x, y, w, h = proof.rect(source)
        link = proof.wait("note's easl link", lambda: m11.words(
            win.capture(), crop_at((x + 5, y + 27, w - 10, h - 30)), phrase))
        prove_flash(proof, kind, target, proof.rect(target), lambda: proof.click(*m10.center(link)))


class CreateDelay(AttentionWire):
    """Delay only successful stroke replies without blocking another tab's connection."""

    def __init__(self, path, upstream):
        super().__init__(path, upstream)
        self.timings = []

    def relay_tab(self, client, connection):
        relay = self
        creates = set()

        class Peer(LiveWire):
            def deliver(self, client, line, kind, payload):
                if kind == "reply" and payload["id"] in creates:
                    creates.remove(payload["id"])
                    arrived = time.monotonic()
                    relay.lock.release()
                    try:
                        time.sleep(.5)
                    finally:
                        relay.lock.acquire()
                    super().deliver(client, line, kind, payload)
                    relay.timings.append((connection, payload["id"], arrived, time.monotonic()))
                else:
                    super().deliver(client, line, kind, payload)

        def request(payload):
            if payload["method"] == "object.create" and payload["params"]["props"].get("kind") == "ink":
                creates.add(payload["id"])

        peer = Peer(self.path, self.upstream)
        peer.stop, peer.lock, peer.trace, peer.connection = self.stop, self.lock, self.trace, connection
        try:
            with client, socket.socket(socket.AF_UNIX) as upstream:
                client.settimeout(1)
                upstream.settimeout(1)
                upstream.connect(str(self.upstream))
                peer.relay(client, upstream, before_request=request)
        except (BrokenPipeError, ConnectionResetError):
            pass
        except (OSError, ValueError, AssertionError, KeyError) as error:
            with self.lock:
                self.failure = error


def prove_switch(proof, wire, other):
    win = proof.window
    proof.resize_for_drawing()
    proof.open_board("Queue destination")
    tabs = proof.tab_ready(2, 1)
    other_before = rpc(proof.host, "board.get", board=other)["objects"]
    destination = PerfBoard(other_before).fit(win)
    destination_title = crop_at((destination[1] + 5, destination[2] + 2, 190, 22))
    live = proof.shot("stroke-queue-destination-control",
                      lambda im: dict(title=m11.words(im, destination_title, "Other board note")))
    origin_x, switch_x = ((left + right - 18) // 2 for left, right in tabs)
    proof.click(origin_x, win.canvas_height + 16)
    proof.tab_ready(2, 0)
    proof.home()
    baseline = proof.objects()
    proof.toolbar("Draw")
    blank = win.capture()
    move = ("mousemove", "--window", win.id)
    starts = [(62 + 46 * i, 600) for i in range(4)]
    paths = [(start, (start[0] + 12, 611), (start[0] + 24, 600)) for start in starts]
    args = [part for points in paths for part in (*move, *points[0], "mousedown", 1, "sleep", .024,
                                                  *tap_path(win, points[1:], delay=.024), "mouseup", 1)]
    with terminal_damage(win, crop=(0, 0, win.width, win.height)) as (_, capture):
        win.xdo(*args, *move, switch_x, win.canvas_height + 16, "click", 1, *move, 5, 120)

        def switched_live():
            im = capture()
            proof.tab_bounds(im, count=2, active=1)
            require(identical(im.crop(destination_title), live.crop(destination_title)), "destination note is not live")
            require(match(im.getpixel((win.width // 2 - 100, 31)), "floating"), "the board has no toolbar")
            return time.monotonic(), im

        switched, other_frame = until("destination live with origin's reply held", win.process, switched_live, interval=.006)
    other_frame.save(proof.box.out / "stroke-queue-other-tab-live.png")
    rows = proof.ink_after(baseline, 4)
    ids = m12.assert_order(proof, rows, starts)

    def delivered():
        trace = wire.records()
        pending, requests, replies = {}, [], []
        for connection, kind, payload in trace:
            if kind not in ("request", "reply"):
                continue
            key = connection, payload["id"]
            if kind == "request" and payload["method"] == "object.create":
                require(key not in pending, f"concurrent stroke requests reused {key}")
                pending[key] = payload["params"]["board"]
                requests.append((key, pending[key]))
            elif kind == "reply" and key in pending:
                pending.pop(key)
                require(payload["ok"], f"stroke refused: {payload}")
                replies.append(payload["result"]["object"]["id"])
        require(len(requests) == len(wire.timings) == 4 and not pending and replies == ids,
                f"wrong stroke create/reply order: {requests}, {replies}")
        require(all(board == proof.board for _, board in requests), f"a queued create targeted the wrong board: {requests}")
        timings = wire.timings[:]
        require(timings[0][2] <= switched < timings[0][3], "tab did not switch with the first successful save unconfirmed")
        delays = [(b - a) * 1000 for _, _, a, b in timings]
        require(all(ms >= 499 for ms in delays), f"host replies not delayed by 500 ms: {delays}")
        return delays, (timings[0][3] - switched) * 1000

    holds, lead = proof.wait("four successful delayed creates", delivered)
    require(rpc(proof.host, "board.get", board=other)["objects"] == other_before, "ink leaked to the destination tab")
    proof.click(origin_x, win.canvas_height + 16)
    proof.tab_ready(2, 0)

    def saved(im):
        for points in paths:
            m12.painted(im, blank, points)
        return dict(strokes=ids, reply_hold_ms=holds, switch_before_first_reply_ms=lead, stroke_starts=starts)

    proof.shot("stroke-queue-four-on-origin", saved)


def prove_long_ink(proof, xinput):
    win = proof.window
    proof.home()
    proof.toolbar("Draw")
    proof.toolbar("red")
    proof.quiet()
    blank = win.capture()
    baseline = proof.objects()
    y = 480
    vertices = [(54 + 5 * i, y - 29 * (i % 2)) for i in range(151)]
    points = [vertices[0]]
    for (x, a), (right, b) in zip(vertices, vertices[1:]):
        points.extend((round(x + (right - x) * t / 5), round(a + (b - a) * t / 5)) for t in range(1, 6))
    require(len(set(points)) == len(points), "the ink input path contains duplicate coordinates")
    proof.move(points[0])
    with proof.box.child("long-ink-xinput", "sh", "-c", 'exec stdbuf -oL "$1" test-xi2 --root >&2',
                         "sh", xinput, env=win.env) as (observer, log):
        until("XInput observer ready", observer, lambda: require("XTEST" in log.read_text(), "no XTEST pointer"))
        offset = log.stat().st_size
        win.xdo("mousedown", 1, "sleep", .06)
        for start in range(1, len(points), 150):
            win.xdo(*tap_path(win, points[start:start + 150], delay=.012))
        win.xdo("mouseup", 1)

        def motions():
            with log.open() as stream:
                stream.seek(offset)
                trace = stream.read()
            events = re.findall(r"^EVENT type \d+ \((RawButtonPress|Motion|RawButtonRelease)\)", trace, re.M)
            require("RawButtonPress" in events and "RawButtonRelease" in events,
                    "XInput did not observe the stroke's press and release")
            count = events[events.index("RawButtonPress"):events.index("RawButtonRelease")].count("Motion")
            require(count == len(points) - 1 and count > 512, f"recorded {count} XI2 moves for {len(points) - 1} inputs")
            return count

        count = until("pointer moves on X11", observer, motions)
    stroke, = proof.ink_after(baseline, 1)
    saved = proof.stroke_screen(stroke)
    errors = [m12.deviation(p, saved) for p in vertices]
    require(len(saved) <= 512 and max(errors) <= 1.25 and math.dist(saved[0], vertices[0]) <= 1 and
            math.dist(saved[-1], vertices[-1]) <= 1, f"teeth or endpoints lost: worst error {max(errors):.2f}px, {len(saved)} points")

    def painted(im):
        for x, row in vertices:
            # The curve through the points rounds each tooth.
            colors = im.crop((x - 2, row - 10, x + 3, row + 10)).getdata()
            require(any(r > 140 and r - g > 85 for r, g, _ in colors), f"no painted tooth at {(x, row)}")
        clear = (vertices[0][0], y - 37, vertices[-1][0], y - 34)
        require(identical(im.crop(clear), blank.crop(clear)), "ink escaped above the teeth")
        return dict(stroke=stroke["id"], xinput_moves=count, saved_points=len(saved), vertices=vertices,
                    max_vertex_error_px=max(errors))

    proof.shot("long-ink-teeth", painted)


def prove_shared_undo(proof, rects):
    win = proof.window
    proof.home()
    original = m12.visible_state(proof.objects())
    proof.press("ctrl+a")
    proof.toolbar("blue")

    def all_blue():
        rows = proof.objects()
        require(all(rows[id]["props"].get("color") == "blue" for id in rects), "restyle not saved")

    proof.wait("three blue drawings reached the host", all_blue)
    ours = proof.objects()
    theirs = rects[0]
    proof.call("object.update", id=theirs, props=dict(color="green"))
    centers = {id: (round(x + w / 2), round(y + h / 2)) for id in rects for x, y, w, h in [proof.rect(id)]}

    def painted_colors(im, names):
        colors = {id: im.getpixel(centers[id]) for id in names}
        expected = {id: tuple(round((217 * v + 38 * BOARD[0]) / 255) for v in m12.SWATCH_RGB[m12.PALETTE.index(name)])
                    for id, name in names.items()}
        require(all(max(abs(a - b) for a, b in zip(colors[id], rgb)) <= 1 for id, rgb in expected.items()),
                f"incorrect drawing colors: {colors}, expected {expected}")
        return colors

    proof.shot("shared-undo-external-green", lambda im: dict(rgb=painted_colors(im, {theirs: "green"})))
    # Undo takes back the last change on the board, whoever made it, and one before it with the next.
    for label, state, notice in (("theirs", m12.visible_state(ours), "Undid: changed a shape"),
                                 ("ours", original, "Undid: changed 3 shapes")):
        proof.press("ctrl+z")

        def undone(im):
            require(m12.visible_state(proof.objects()) == state, "Undo did not take back exactly the last change")
            colors = painted_colors(im, {id: state[id]["props"]["color"] for id in rects})
            return dict(colors=colors, footer=m11.reading(im, footer(win), notice))

        proof.shot(f"shared-undo-{label}", undone)


def prove_empty_prompt(proof, config):
    win = proof.window
    for scale in m10.LEVELS[1:]:
        proof.press(m10.BIGGER)
        proof.preference(config, "chrome-text-size", str(scale))
    win.canvas_height = win.height - 66
    proof.surface("empty-notice-roomy-control", (0, 60, win.width, win.canvas_height), "Board is empty")
    win.xdo("windowsize", "--sync", win.id, 960, 300)
    win.height, win.canvas_height = 300, 234
    proof.press("ctrl+i")
    proof.type("Overlap check")
    proof.move((5, 150))

    def no_overlap(im):
        dock = proof.dock(im)
        m11.words(im, proof.in_dock(im), "Overlap check")
        above = (0, 0, win.width, dock[1])
        toolbar_top = (200, 0, win.width - 200, min(90, dock[1]))
        bar = m12.surface_box(im, toolbar_top, "floating")
        notice = m12.surface_box(im, (200, 12, win.width - 200, dock[1]), "body")
        lines = list(m10.text_lines(im, above))
        if notice:
            m11.words(im, above, "Board is empty", lines=lines)
            m11.words(im, above, "Open File", lines=lines)
            require(notice[3] < dock[1], f"empty notice is clipped by the Prompt: {notice}, {dock}")
        else:
            require(not any("board is" in m11.normalized(text) or "open file" in m11.normalized(text)
                            for text, _ in lines), f"part of the empty notice is still visible: {lines}")
        overlap = m12.overlap(notice, dock) + m12.overlap(bar, dock) + m12.overlap(bar, notice)
        require(overlap == 0, f"short window overlays collide: notice {notice}, Prompt {dock}, toolbar {bar}")
        return dict(size=im.size, chrome_percent=150, notice=notice, prompt=dock, toolbar=bar, overlap_px=overlap)

    proof.shot("empty-prompt-150-960x300", no_overlap)
    proof.press("ctrl+a", "BackSpace", "Escape")
    proof.press(m10.USUAL)
    proof.preference(config, "chrome-text-size", "100")


def prove_drop(proof, wire, note, method):
    win = proof.window
    proof.resize_for_drawing()
    proof.home()
    before = proof.objects()
    offset = len(wire.records())
    wire.gate_next_reply(method)
    if method == "object.delete":
        proof.click_tile(note, header=True)
        proof.press("BackSpace")
    else:
        x, y, w, _ = proof.rect(note)
        point = (round(x + w / 2), round(y + 12))
        proof.drag_path((point, (point[0] + 32, point[1] + 16)))

    def held():
        packets = [p for _, k, p in wire.records()[offset:] if k == "held"]
        require(len(packets) == 1 and packets[0]["ok"], f"no successful {method} reply stalled: {packets}")
        return packets[0]["id"]

    pending_id = proof.wait(f"pending {method}", held)
    proof.toolbar("Draw")
    blank = win.capture()
    points = ((130, 557), (170, 570), (205, 552))
    proof.drag_path(points)

    def queued(im):
        m12.painted(im, blank, points)
        return dict(points=points)

    proof.shot(f"drop-{method}-queued-ink", queued)
    require(not any(k == "request" and p["method"] == "object.create" for _, k, p in wire.records()[offset:]),
            "the ink was not queued: it reached the host while the edit was pending")
    wire.disconnect()
    wire.stop.set()

    def notices(im):
        after = proof.objects()
        require((set(after) == set(before) - {note} if method == "object.delete" else
                 set(after) == set(before) and after[note]["frame"] != before[note]["frame"]),
                "host did not commit the pending edit or received the queued stroke")
        require(identical(im.crop((118, 540, 215, 581)), blank.crop((118, 540, 215, 581))),
                "the lost queued stroke still paints on the canvas")
        return dict(held_rpc_id=pending_id, method=method, footer=m11.reading(im, footer(win), DROP[method]))

    proof.shot(f"drop-{method}-both-notices", notices)


def prove_seam(proof):
    win = proof.window
    proof.home()
    zoom, ox, oy = proof.camera
    require(zoom == 1, "the seam fixture must paint at 100%")
    proof.press(HIDE)

    def seam(im):
        left, right = [round(ox + x) for x in (127, 128)]
        y = math.floor(oy + 100.25)
        blue_x = round(ox + 92)
        edge = range(y - 5, y + 6)
        profiles = [[im.getpixel((x, row)) for row in edge] for x in range(left - 2, right + 3)]
        require(all(profile == profiles[0] for profile in profiles), f"ink edge seam at x={left}/{right}: {profiles}")
        profile = profiles[0]
        require(BOARD in profile and RED in profile and any(BOARD[0] < r < RED[0] and r > g > b for r, g, b in profile),
                f"not a visible anti-aliased red edge: {profile}")
        require(im.getpixel((blue_x, y - 6)) == BLUE and im.getpixel((blue_x, y)) == RED,
                "the blue middle stroke did not render behind the last red stroke")
        return dict(tile_edge_screen_px=(left, right), rows=list(edge), adjacent_rgb_profiles=profiles,
                    blue_arm=im.getpixel((blue_x, y - 6)), crossing=im.getpixel((blue_x, y)))

    proof.shot("ink-interleaved-color-edge", seam)
    proof.press("Escape")


def journey(box, viewer, easld, receipt, save, *, zmx):
    receipt["executables"] = {key: sha256(path) for key, path in (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    for key in ("PATH", "LD_LIBRARY_PATH", "TESSDATA_PREFIX", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    os.environ.clear()
    os.environ.update(box.env)
    xinput = shutil.which("xinput")
    require(xinput, "M13 needs xinput in PATH to record raw moves, as in the M10 replay")
    config = box.home / "desktop-config"
    m10.chrome_config(config)
    bin_dir = box.home / ".local/bin"
    bin_dir.mkdir(parents=True)
    (bin_dir / "zmx").symlink_to(zmx)
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        daemon, endpoint, board, namespace, sessions = host
        display, env = software_display(box, stack, screen=(max(GRID_WIDTHS) + 16, 880))
        env = dict(env, PATH=f"{bin_dir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace), EASL_DESKTOP_CONFIG_DIR=str(config))
        proof = m12.Replay(box, endpoint, board, None, receipt, save)
        m10.private_terminals(box)

        def board_named(title):
            root = box.scratch / title
            root.mkdir()
            return rpc(endpoint, "board.open", root=str(root))["board"]

        @contextmanager
        def launch(name, socket=endpoint):
            with box.child(name, viewer, "--socket", socket, "--board", proof.board, "--no-recent", env=env) as (proc, proof.log):
                proof.window = Window(box, display, proc)
                until("live board ready", proc, lambda: require("board.get loaded " in proof.log.read_text(), "board not loaded"))
                proof.quiet()
                yield
                proof.window.quit()

        proof.board = board_named("Dot lattice")
        proof.create("note", (-66, -24, 132, 48), title="Grid anchor")
        with launch("m13-grid"):
            prove_grid(proof)

        proof.board = board_named("Author marks")
        terminal = proof.create("terminal", (0, 0, 290, 170), name="Cedar", title="Stable shell")

        def authored(kind, frame, **props):
            return proof.call("object.create", type=kind, overlap="allow", frame=dict(zip("xywh", frame)),
                              props=props, caller=terminal)["object"]["id"]

        note = authored("note", (320, 50, 370, 105), title="Authored note", markdown="Written by an agent.")
        group = authored("group", (300, 0, 420, 192), title="Authored group", members=[note])
        short = authored("note", (320, 220, 370, 100), title="N", markdown="A short title and a long author.")
        with launch("m13-authors"):
            prove_authors(proof, config, terminal, note, group, short, sessions)

        proof.board = board_named("Entered group")
        members = [proof.create("note", (x, 52, 120, 110), title=title, markdown=text)
                   for x, title, text in ((32, "Member A", "First member"), (220, "Member B", "Second member"))]
        group = proof.create("group", (0, 0, 380, 225), title="Working area", members=members)
        other = proof.create("note", (435, 52, 140, 110), title="Outside", markdown="Outside group")
        with launch("m13-group"):
            prove_group(proof, group, members, other)

        proof.board = board_named("Reveals")
        target = proof.create("note", (420, 0, 300, 175), title="Quartz destination", key="review/emerald", markdown="The destination note.")
        source = proof.create("note", (0, 0, 290, 175), title="Source", markdown=(
            f"[Jump to Emerald](easl:key/review%2Femerald)\n\n[Jump by ID](easl:object/{target})"))
        with launch("m13-reveals"):
            prove_jumps(proof, source, target)

        other = board_named("Queue destination")
        rpc(endpoint, "object.create", board=other, type="note", frame=dict(x=0, y=0, w=215, h=120),
            props=dict(title="Other board note", markdown="Stay on this board."))
        proof.board = board_named("Queue origin")
        proof.create("note", (0, 0, 250, 145), title="Original board note")
        delayed = CreateDelay(box.home / "ink-delay.sock", endpoint).start(box, stack)
        with launch("m13-queue", delayed.path):
            prove_switch(proof, delayed, other)

        proof.board = board_named("Long ink")
        proof.create("note", (0, 0, 215, 125), title="Ink anchor")
        with launch("m13-teeth"):
            prove_long_ink(proof, xinput)

        proof.board = board_named("Partial Undo")
        shapes = [proof.call("object.create", type="shape", frame=dict(x=165 * i, y=0, w=110, h=72),
                             props=dict(kind="rect", fill="solid", color=color))["object"]["id"]
                  for i, color in enumerate(("red", "orange", "violet"))]
        with launch("m13-shared-undo"):
            prove_shared_undo(proof, shapes)

        proof.board = board_named("Empty Prompt")
        with launch("m13-empty-prompt"):
            prove_empty_prompt(proof, config)

        for method in ("object.update", "object.delete"):
            proof.board = board_named(f"Lost link {method}")
            note = proof.create("note", (0, 0, 250, 130), title="Edited over a slow link")
            wire = LiveWire(box.home / f"{method}.sock", endpoint).start(box, stack)
            with launch(f"m13-drop-{method}", wire.path):
                prove_drop(proof, wire, note, method)

        proof.board = board_named("Ink seams")
        proof.create("note", (0, 0, 256, 54), title="Ink edge anchor")
        proof.call("object.create", type="shape", frame=dict(x=42, y=98.25, w=162, h=4),
                   props=dict(kind="ink", color="red", points=[[2, 2], [160, 2]]))
        proof.call("object.create", type="shape", frame=dict(x=90.5, y=84, w=4, h=34),
                   props=dict(kind="ink", color="blue", points=[[2, 2], [2, 32]]))
        proof.call("object.create", type="shape", frame=dict(x=42, y=98.25, w=162, h=4),
                   props=dict(kind="ink", color="red", points=[[2, 2], [160, 2]]))
        with launch("m13-ink-edge"):
            prove_seam(proof)
        require(daemon.poll() is None, "private host exited before cleanup")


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
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)), "M13 behavior on private X11",
               dict(ok=False, frames={}, cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
