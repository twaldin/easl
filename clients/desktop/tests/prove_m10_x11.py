#!/usr/bin/env python3
"""Replay M10 on private X11, easld and zmx. Scrolling both ways at once is left out without sway, Xwayland and xinput."""

import argparse
from contextlib import ExitStack
import csv
import os
from pathlib import Path
import re
import select
import shlex
import shutil
import signal
import socket
import struct
import sys
import time

sys.dont_write_bytecode = True

from PIL import Image, ImageChops, ImageOps

import prove_m8_x11 as m8
import prove_m9_x11 as m9
from prove_x11 import (config_dir, MenuBar,
    LiveWire, PerfBoard, SIGNALS, TERMINAL_PROMPT, TILE_HEADER, Window, identical, interrupts, isolate, load_factor, match,
    owned_terminal_board, owned_terminal_pid, quiet, record, require, rpc, save_json, say, scrimmed, sha256,
    software_display, terminal_glyphs, until,
)

INCREASE = "Increase Chrome Text Size"
DECREASE = "Decrease Chrome Text Size"
# Linux gives them no keys: these are the proofs' own.
BIGGER, SMALLER, USUAL = "ctrl+shift+F10", "ctrl+shift+F9", "ctrl+shift+F11"
RESET = "Reset Chrome Text Size"
DIAGONAL = "Allow Diagonal Board Scrolling"
DIAGONAL_NEEDS = "sway", "Xwayland", "xinput"
DANGER = (0xff, 0x66, 0x5c)
RESTART = "Stops the current session and starts a fresh one."
LEVELS = (100, 115, 130, 150)
GRID = [(270 * col, 224 * row, 256, 210) for row in range(3) for col in range(4)]
SCREEN = (1280, 880)


def chrome_config(path):
    config_dir(path)
    modifiers = dict(control=True, shift=True, alt=False, platform=False, function=False)
    save_json(path / "shortcuts.json", dict(overrides={
        id: dict(key=keys.rpartition("+")[2].lower(), modifiers=modifiers)
        for id, keys in (("increaseChromeText", BIGGER), ("decreaseChromeText", SMALLER), ("resetChromeText", USUAL))}))


def text_lines(image, crop):
    text = m9.read_ink(image.crop(crop), page=11, tsv=True)
    lines = {}
    for row in csv.DictReader(text.splitlines(), delimiter="\t", quoting=csv.QUOTE_NONE):
        if word := row["text"]:
            key = tuple(row[k] for k in ("block_num", "par_num", "line_num"))
            x, y, w, h = (int(row[k]) for k in ("left", "top", "width", "height"))
            lines.setdefault(key, []).append((word, (crop[0] + (x - 16) / 4, crop[1] + (y - 16) / 4,
                                                      crop[0] + (x - 16 + w) / 4, crop[1] + (y - 16 + h) / 4)))
    for words in lines.values():
        yield " ".join(word for word, _ in words), tuple(
            fn(bounds[i] for _, bounds in words) for i, fn in enumerate((min, min, max, max)))


def filled(image, crop, color):
    """The bounds of what has just this color in `crop`."""
    part = image.crop(crop).convert("RGB")
    off = ImageChops.difference(part, Image.new("RGB", part.size, color)).convert("L")
    bounds = off.point(lambda value: 255 * (value == 0)).getbbox()
    return bounds and tuple(crop[i % 2] + at for i, at in enumerate(bounds))


def center(bounds):
    left, top, right, bottom = bounds
    return round((left + right) / 2), round((top + bottom) / 2)


def private_terminals(box):
    received, reader = box.scratch / "pty-input", box.scratch / "raw-pty.py"
    received.mkdir()
    reader.write_text(r'''import os
from pathlib import Path
import sys
import tty

tty.setraw(0)
os.write(1, b"\033[?2004h\033[?25l\033[48;2;38;86;62m\033[38;2;255;230;0mEASL READY\033[0m\r\n")
with (Path(sys.argv[1]) / os.environ["EASL_TILE_ID"]).open("ab", buffering=0) as log:
    while data := os.read(0, 65536):
        log.write(data)
''', encoding="utf-8")
    with (box.home / "terminal.rc").open("a", encoding="utf-8") as rc:
        rc.write("exec " + shlex.join([sys.executable, str(reader), str(received)]) + "\n")
    return received


class Replay(m9.Replay):
    def half(self):
        """Home, then 50% around the middle of the canvas, and not around what is selected."""
        self.press("Escape")
        self.home()
        self.press("3")
        self.camera = PerfBoard(self.initial.values()).after(self.window, self.camera, "3")
        quiet(self.window.process)

    def collapse_wheel(self, notes):
        self.pick(*notes, header=True)
        self.ids(set(notes))
        self.press("ctrl+shift+m")
        self.shot("n1-nine-mentions", lambda im: self.more(im, 6))
        self.click(*self.receipt["frames"]["n1-nine-mentions"]["click"])

        def button(image):
            dock = self.view(image)
            words = self.dock_words(image)
            hits = [(round(x + w / 2), round(y + h / 2)) for word, x, y, w, h in words if word == "Collapse"]
            require(len(hits) == 1, f"expected the Collapse button, saw {words}")
            return dict(button=hits[0], region=(0, 32, image.width, dock))

        self.shot("n1-collapse-button", button)
        fields = self.receipt["frames"]["n1-collapse-button"]
        self.window.xdo("mousemove", "--window", self.window.id, *fields["button"])
        quiet(self.window.process)
        before = self.window.capture().crop(fields["region"])
        for notch in (5, 4):
            self.window.xdo("click", notch)
            quiet(self.window.process)

            def check(image):
                require(identical(before, image.crop(fields["region"])), "wheel over Collapse moved the canvas")
                return dict(button=fields["button"], canvas_identical=True)

            self.shot(f"n1-collapse-wheel-{notch}", check)
        self.evidence("N1", region=fields["region"], wheel_buttons=[5, 4])

    def paste_block(self, path, offset, note):
        data = path.read_bytes()[offset:] if path.exists() else b""
        require(data.startswith(m8.OPEN) and data.endswith(m8.CLOSE)
                and data.count(m8.OPEN) == data.count(m8.CLOSE) == 1,
                f"expected one complete, framed paste to the target PTY, got {data!r}")
        text = data[len(m8.OPEN):-len(m8.CLOSE)]
        require(text.startswith(f'<canvas-mentions board="{self.board}"'.encode())
                and text.endswith(b"</canvas-mentions>\r") and b"\x1b" not in text
                and f'[1] note {note} "Alpha"\r    Ledger entry 101\r'.encode() in text,
                f"wrong mention in paste: {text!r}")
        return data

    def budget(self, note, grid, far, sessions, received, zmx):
        path = received / far

        def clients():
            rows = sessions()
            return [int(rows.get(f"canvas-{id}", {}).get("clients", "0")) for id in (*grid, far)]

        def settle(last):
            def check():
                seen = clients()
                require(sum(seen) == 12 and max(seen) == 1 and seen[-1] == last,
                        f"expected 12 live attaches and {last} for Far, saw {seen}")
                return seen
            return self.wait("fill all 12 attach slots", check)

        def zmx_children():
            found = set()
            for thread in Path(f"/proc/{self.window.process.pid}/task").iterdir():
                try:
                    children = (thread / "children").read_text().split()
                except FileNotFoundError:
                    continue
                for pid in children:
                    try:
                        if (Path("/proc") / pid / "exe").readlink() == zmx:
                            found.add(pid)
                    except FileNotFoundError:
                        pass
            return len(found)

        def select_far():
            x, y, _, _ = self.rect(far)
            self.click(x + 16, y + 12)

        self.half()
        self.pick(note, header=True)
        self.press("ctrl+shift+m")
        select_far()
        settle(1)
        self.press("Left", "Left", "Left")
        settle(0)
        self.shot("n2-twelve-visible-far-offscreen", self.deselected)
        require(not path.read_bytes(), "Far already has PTY input")
        started = time.monotonic()
        self.press(m9.PASTE_KEY)
        borrowed, landed, returned, block = False, None, None, None
        timeline = []
        while time.monotonic() - started < 5 * load_factor():
            seen = clients()
            now = time.monotonic() - started
            children = zmx_children()
            timeline.append(dict(seconds=round(now, 3), clients=seen, zmx_children=children))
            require(sum(seen) <= 12 and max(seen) <= 1 and children <= 12,
                    f"attach limit exceeded: {timeline[-1]}")
            borrowed |= seen[-1] == 1 and sum(seen[:-1]) == 11
            if landed is None and path.read_bytes().endswith(m8.CLOSE):
                block = self.paste_block(path, 0, note)
                landed = now
            if borrowed and landed is not None and seen == [1] * 12 + [0]:
                returned = now
                break
            time.sleep(.04)
        self.evidence("N2-budget", timeline=timeline, pasted_at_s=landed, returned_at_s=returned)
        require(borrowed and landed is not None and returned is not None and 1.5 <= returned - landed <= 4 * load_factor(),
                f"slot did not return about 2 seconds after the framed write: paste {landed}, return {returned}")
        self.shot("n2-twelve-visible-again", lambda im: self.chips(im, 0))

        self.half()
        self.pick(note, header=True)
        self.press("ctrl+shift+m")
        select_far()
        settle(1)
        self.press("1")
        self.shot("n2-target-at-ten-percent", lambda im: self.zoom_is(im, far, 10))
        self.wait("Far shows its screen at ten percent too", lambda: require(clients()[-1] == 1, "Far is not attached"))
        self.press(m9.PASTE_KEY)
        small = self.wait("complete 10% paste", lambda: self.paste_block(path, len(block), note))
        self.shot("n2-ten-percent-paste-consumed", lambda im: self.zoom_is(im, far, 10) | self.chips(im, 0))

        def ready(image):
            # The keys zoom around what is selected.
            shown = self.zoom_is(image, far, 50)
            left, top, right, bottom = self.outline(image)
            crop = (left + 2, top + TILE_HEADER // 2, right - 2, bottom - 2)
            return shown | dict(ready_ink=terminal_glyphs(image, crop, TERMINAL_PROMPT, .5).histogram()[255])

        started = time.monotonic()
        self.press("3")
        until("ready preview restored within 1.5 seconds", self.window.process,
              lambda: ready(self.window.capture()), timeout=1.5)
        preview = time.monotonic() - started
        left, top, right, bottom = self.outline(self.shot("n2-ten-percent-to-ready-preview", ready))
        self.click((left + right) / 2, top + (bottom - top) * .65)
        self.type("ready-input")
        expected = block + small + b"ready-input"
        self.wait("typing reaches the same ready PTY", lambda: require(path.read_bytes() == expected,
                                                                      "wrong PTY input after restoring preview"))
        self.press("ctrl+shift+Escape")
        require(all(not (received / id).exists() or not (received / id).read_bytes() for id in grid),
                "a visible terminal received input meant for Far")
        self.evidence("N2-preview", zoom_percent=10, restore_zoom_percent=50, preview_seconds=preview,
                      framed_pastes=2, typing="ready-input", terminal=far)

    def chrome(self, image, level, *, menu=False):
        """The footer of `level`, and the Prompt's top, which an open menu is over."""
        win = self.window
        footer = round(44 * level / 100)
        y = win.height - footer
        require(match(image.getpixel((4, y + 3)), "panel") and not match(image.getpixel((4, y - 3)), "panel"),
                f"footer did not start at the expected {level}% boundary y={y}")
        return dict(chrome_percent=level, footer_pixels=footer, dock_top=None if menu else self.view(image))

    def view_command(self, label, scale, *, capture=None, click=True):
        menus = MenuBar(self.window, scale)
        _, sub = menus.go("View", label)

        def read(image):
            text = " ".join(text for text, _ in text_lines(image, menus.lit(image, sub)))
            require(label.lower() in text.lower(), f"the View menu shows {text!r} for {label!r}")
            return self.chrome(image, scale, menu=True) | dict(label=label, ocr=text)

        if capture:
            self.shot(capture, read)
        else:
            self.wait(f"{label!r} in the View menu", lambda: read(self.window.capture()))
        if click:
            self.press("Return")

    def change_chrome(self, config, action, old, new, *, changed=True, key=None):
        quiet(self.window.process)
        if key:
            self.press(key)
        else:
            self.view_command(action, old)
        self.window.canvas_height = self.window.height - round(44 * new / 100)
        quiet(self.window.process)
        self.wait(f"apply {new}% chrome", lambda: self.chrome(self.window.capture(), new))
        if changed:
            self.preference(config, "chrome-text-size", str(new))

    def preference(self, config, name, value):
        def saved():
            file = config / name
            require(file.exists() and file.read_text() == value, f"expected {name} to persist {value!r}")
        self.wait(f"save {name}", saved)

    def press_restart(self, right, top):
        """The control in the title bar of the terminal with this corner, which is there once the pointer is."""
        at = round(right - 34), round(top + TILE_HEADER / 2)
        self.window.xdo("mousemove", "--window", self.window.id, *at)
        quiet(self.window.process)
        self.click(*at)

    def restart_sheet(self, tile, scale, sessions):
        x, y, w, _ = self.rect(tile)
        before = self.wait("restart fixture owns a live PTY", lambda: owned_terminal_pid(
            sessions(), self.box.home, self.board, tile, 1))
        self.press_restart(x + w, y)
        win = self.window

        def check(image):
            require(scrimmed(win, image), "restart sheet is not open")
            half = round(210 * scale / 100)
            crop = (win.width // 2 - half + 9, win.height // 4,
                    win.width // 2 + half - 9, 3 * win.height // 4)
            lines = list(text_lines(image, crop))
            title = next((box for line, box in lines if line == "Restart terminal?"), None)
            detail = next((box for line, box in lines if line.rstrip(".") == RESTART.rstrip(".")), None)
            require(title and detail, f"wrong restart sheet: {lines!r}")
            red = filled(image, crop, DANGER)
            require(red and detail[3] < red[1] and red[2] < crop[2], f"the red button is at {red}, below {detail} in {crop}")
            # Keep the Cancel focus outline from being recognized as part of its label.
            cancel = m9.read_ink(image.crop((crop[0], red[1], red[0] - 1, red[3])).convert("L")
                                 .point(lambda value: 255 if value >= 180 else 0))
            # Dark on red, which OCR does not read beside the rest. Without its round corners.
            restart = m9.read_ink(ImageOps.invert(ImageOps.autocontrast(
                image.crop((red[0] + 8, red[1], red[2] - 8, red[3])).convert("L"))))
            require(cancel == "Cancel" and re.fullmatch(r"Restart Ctr.{1,3}Backspace", restart),
                    f"wrong restart controls: {cancel!r} and {restart!r}")
            return dict(chrome_percent=scale, detail=RESTART, buttons=[cancel, restart], red=red,
                        title_height=title[3] - title[1])

        label = f"restart-sheet-{scale}"
        self.shot(label, check)
        fields = self.receipt["frames"][label]
        self.press("Escape")
        quiet(win.process)
        def cancelled():
            require(not scrimmed(win, win.capture()), "Escape did not dismiss the restart sheet")
            require(owned_terminal_pid(sessions(), self.box.home, self.board, tile, 1) == before,
                    "Cancel restarted the process")
        self.wait("cancel closes the sheet and preserves the running process", cancelled)
        return fields["title_height"]

    def scroll_pan(self, pointer, *, enabled, label, tile):
        self.home()
        self.pick(tile, header=True)
        pointer.move(self.window, (840, 120))
        pointer.scroll(1, 1)
        time.sleep(.3)
        self.shot(f"{label}-before", self.selected)
        before = self.receipt["frames"][f"{label}-before"]["bounds"]
        sent = ((20, 7), (7, 20)) if not enabled else ((20, 14),)
        for dx, dy in sent:
            hardware = pointer.scroll(dx, dy)
            axes = (dx > dy or enabled, dy > dx or enabled)

            def check(image):
                bounds = self.selected(image)["bounds"]
                delta = [new - old for old, new in zip(before, bounds)]
                require(delta[:2] == delta[2:] and all(abs(v) >= 4 if moves else v == 0
                                                       for v, moves in zip(delta[:2], axes)),
                        f"expected translation on axes {axes}, saw {delta}")
                return dict(xi2_scroll_valuators=hardware, camera_delta=delta[:2], diagonal=enabled, bounds=bounds)

            frame = f"{label}-{dx}-{dy}"
            self.shot(frame, check)
            before = self.receipt["frames"][frame]["bounds"]
            time.sleep(.3)

    def space_drag(self, tile):
        self.home()
        self.pick(tile, header=True)
        before = self.wait("selected anchor before Space-drag", lambda: self.selected(self.window.capture()))["bounds"]
        self.window.drag((810, 100), (850, 142))

        def check(image):
            bounds = self.selected(image)["bounds"]
            delta = [b - a for a, b in zip(before, bounds)]
            require(delta == [40, 42, 40, 42], f"Space-drag must move on both axes even when diagonal scroll is off: {delta}")
            return dict(camera_delta=delta[:2])

        self.shot("diagonal-off-space-drag", check)

    def tile_first(self, pointer, note, enabled):
        self.home()
        self.press("Escape")
        x, y, w, h = self.rect(note)
        inside = tuple(map(round, (x + 6, y + TILE_HEADER + 7, x + w - 12, y + h - 4)))
        header = tuple(map(round, (x, y, x + w, y + TILE_HEADER)))
        content = (0, 32, self.window.width, self.window.canvas_height - 105)
        pointer.move(self.window, center(inside))
        pointer.scroll(1, 1)
        quiet(self.window.process)
        before = self.wait("note has visible text", lambda: self.note_text(inside))
        hardware = pointer.scroll(6, 14)

        def check(image):
            require(not identical(before.crop(inside), image.crop(inside)), "the wheel did not scroll note text")
            require(identical(before.crop(header), image.crop(header)), "the note's header moved with its body")
            left, top, right, bottom = content
            ix, iy, iw, ih = map(round, (x, y, x + w, y + h))
            exterior = ((left, top, right, iy), (left, iy, ix, ih), (iw, iy, right, ih), (left, ih, right, bottom))
            require(all(identical(before.crop(rect), image.crop(rect)) for rect in exterior),
                    "wheel over the scrollable note also panned the canvas")
            return dict(note_scrolled=True, canvas_unchanged=True, xi2_scroll_valuators=hardware, diagonal=enabled)

        self.shot(f"diagonal-{'on' if enabled else 'off'}-tile-first", check)

    def note_text(self, crop):
        image = self.window.capture()
        text = m9.read_ink(image.crop(crop), page=6)
        require("Ledger row" in text, f"no fixture text in the note: {text!r}")
        return image


class Pointer:
    """Send a single Wayland pointer frame and observe its two axes in one X11 RawMotion event."""

    def __init__(self, connection, log):
        self.connection, self.log = connection, log
        self.input = connection.makefile("rb")
        self.send(self.message(1, 1, 2))  # wl_display.get_registry
        advertised = self.sync(3)
        for id, name in ((4, "wl_seat"), (5, "zwlr_virtual_pointer_manager_v1")):
            require(name in advertised, f"private compositor did not advertise {name}")
            encoded = name.encode() + b"\0"
            body = struct.pack("=II", advertised[name], len(encoded)) + encoded.ljust((len(encoded) + 3) & ~3, b"\0")
            body += struct.pack("=II", 1, id)
            self.send(struct.pack("=II", 2, ((len(body) + 8) << 16)) + body)  # wl_registry.bind
        self.send(self.message(5, 0, 4, 6))  # create_virtual_pointer(seat, new_id)
        self.entered = False
        self.sync(7)
        self.callback = 8

    @staticmethod
    def message(object_id, opcode, *args):
        return struct.pack(f"=II{len(args)}I", object_id, (8 + 4 * len(args)) << 16 | opcode, *args)

    def send(self, *messages):
        self.connection.sendall(b"".join(messages))

    def sync(self, callback):
        self.send(self.message(1, 0, callback))
        globals = {}
        while True:
            head = self.input.read(8)
            require(len(head) == 8, "compositor closed the virtual-pointer connection")
            id, packed = struct.unpack("=II", head)
            opcode = packed & 65535
            data = self.input.read((packed >> 16) - 8)
            require((id, opcode) != (1, 0), f"Wayland protocol error: {data!r}")
            if (id, opcode) == (callback, 0):
                return globals
            if (id, opcode) == (2, 0):
                number, size = struct.unpack_from("=II", data)
                globals[data[8:8 + size - 1].decode()] = number

    def move(self, window, point):
        origin = window.xdo("getwindowgeometry", "--shell", window.id).decode()
        root = [v + int(re.search(rf"^{axis}=(-?\d+)$", origin, re.M)[1]) for v, axis in zip(point, ("X", "Y"))]
        if not self.entered:
            # Give Xwayland the compositor's pointer focus once. XTEST can then
            # position the X11 sprite without changing the focused Wayland surface.
            millis = int(time.monotonic() * 1000) & 0xFFFFFFFF
            self.send(self.message(6, 1, millis, *root, *SCREEN), self.message(6, 4))
        else:
            window.xdo("mousemove", "--window", window.id, *point)

        def moved():
            report = window.xdo("getmouselocation", "--shell").decode()
            actual = [int(re.search(rf"^{axis}=(-?\d+)$", report, re.M)[1]) for axis in ("X", "Y")]
            require(all(abs(a - b) <= 1 for a, b in zip(actual, root)),
                    f"virtual pointer is at {actual}, expected {root} over the X11 viewer")
        until("pointer over the X11 viewer", window.process, moved, timeout=3)
        self.entered = True

    def scroll(self, dx, dy):
        return self.scroll_burst((dx, dy))[0]

    def scroll_burst(self, *deltas):
        offset = self.log.stat().st_size
        millis = int(time.monotonic() * 1000) & 0xFFFFFFFF
        self.send(*(message for dx, dy in deltas for message in (
            self.message(6, 3, millis, 1, dx * 256), self.message(6, 5, 1),
            self.message(6, 3, millis, 0, dy * 256), self.message(6, 5, 1), self.message(6, 4))))
        self.sync(self.callback)
        self.callback += 1
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            with self.log.open() as log:
                log.seek(offset)
                blocks = re.split(r"^EVENT type \d+ ", log.read(), flags=re.M)
            samples = []
            for block in blocks:
                if block.startswith("(RawMotion)"):
                    values = {int(axis): abs(float(raw)) for axis, raw in re.findall(
                        r"^\s*([23]): [^\n(]+\(([-\d.]+)\)", block, re.M)}
                    if values.get(2) and values.get(3):
                        samples.append(values)
            if len(samples) >= len(deltas):
                require(len(samples) == len(deltas), f"extra dual-axis XI2 events: {samples}")
                for (dx, dy), values in zip(deltas, samples):
                    require(abs(values[2] / values[3] - dx / dy) < .08,
                            f"wrong horizontal-to-vertical XI2 ratio: {values} for {dx}, {dy}")
                return [dict(horizontal=values[2], vertical=values[3]) for values in samples]
            time.sleep(.02)
        raise AssertionError(f"missing dual-axis XI2 RawMotion for {deltas}; see m10-xi2.log")


def left_out():
    """Whether this machine cannot scroll both ways at once, which it then says."""
    absent = [name for name in DIAGONAL_NEEDS if not shutil.which(name)]
    if absent:
        say(f"SKIP scrolling both ways at once: this machine has no {', '.join(absent)}")
    return bool(absent)


def diagonal_display(box, stack, base):
    paths = {name: shutil.which(name) for name in DIAGONAL_NEEDS}
    runtime = Path(box.env["XDG_RUNTIME_DIR"])
    config = box.scratch / "headless-sway.conf"
    config.write_text(f"xwayland disable\ndefault_border none\noutput HEADLESS-1 mode {SCREEN[0]}x{SCREEN[1]}\n",
                      encoding="utf-8")
    env = dict(box.env, WLR_BACKENDS="headless", WLR_HEADLESS_OUTPUTS="1", WLR_RENDERER="pixman",
               WLR_LIBINPUT_NO_DEVICES="1")
    if "LD_LIBRARY_PATH" in os.environ:
        env["LD_LIBRARY_PATH"] = os.environ["LD_LIBRARY_PATH"]
    sway, _ = stack.enter_context(box.child("m10-sway", paths["sway"], "-c", config, env=env))

    def socket_ready():
        paths = [p for p in runtime.glob("wayland-*") if p.is_socket()]
        require(len(paths) == 1, f"expected one private Wayland socket, got {paths}")
        return paths[0]

    endpoint = until("headless Wayland socket", sway, socket_ready)
    read_fd, write_fd = os.pipe()
    with os.fdopen(read_fd, "rb", buffering=0) as ready, interrupts:
        try:
            stack.enter_context(box.child("m10-xwayland", paths["Xwayland"], "-displayfd", str(write_fd),
                                          "-geometry", f"{SCREEN[0]}x{SCREEN[1]}", "-shm", "-noreset",
                                          "-nolisten", "unix", "-nolisten", "tcp", "-ac",
                                          pass_fds=(write_fd,), env=dict(env, WAYLAND_DISPLAY=endpoint.name)))
        finally:
            os.close(write_fd)
        deadline, report = time.monotonic() + 8, b""
        while not report.endswith(b"\n"):
            require(select.select([ready], [], [], max(0, deadline - time.monotonic()))[0],
                    "private Xwayland did not report its display")
            chunk = ready.read(16)
            require(chunk, "private Xwayland exited without reporting its display")
            report += chunk
    require(report.strip().isdigit(), f"bad Xwayland display report: {report!r}")
    display = dict(base, DISPLAY=f":{int(report)}")
    display.pop("XAUTHORITY", None)
    observer, log = stack.enter_context(box.child("m10-xi2", "sh", "-c", 'exec "$1" test-xi2 --root >&2',
                                                   "sh", paths["xinput"], env=dict(env, DISPLAY=display["DISPLAY"])))
    until("XInput observer", observer, lambda: require("XTEST" in log.read_text(), "xinput not ready"))
    conn = stack.enter_context(socket.socket(socket.AF_UNIX))
    conn.settimeout(3)
    conn.connect(str(endpoint))
    pointer = Pointer(conn, log)
    stack.callback(pointer.input.close)
    return display, pointer


def journey(box, viewer, easld, receipt, save, *, zmx):
    receipt["executables"] = {name: sha256(path) for name, path in (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    bin_dir = box.home / ".local/bin"
    bin_dir.mkdir(parents=True)
    (bin_dir / "zmx").symlink_to(zmx)
    config = box.home / "m10-config"
    chrome_config(config)
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, board, namespace, sessions = host
        received = private_terminals(box)
        display, env = software_display(box, stack)
        env = dict(env, PATH=f"{bin_dir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace),
                   EASL_DESKTOP_CONFIG_DIR=str(config))
        wire = LiveWire(box.home / "viewer.sock", endpoint).start(box, stack)
        replay = Replay(box, endpoint, board, wire, receipt, save)

        def launch(name, *, scale=100, viewer_env=env, x11=display):
            proc, replay.log = stack.enter_context(box.child(name, viewer, "--socket", wire.path,
                                                            "--board", replay.board, "--no-recent", env=viewer_env))
            replay.window = Window(box, x11, proc)
            replay.window.canvas_height = replay.window.height - round(44 * scale / 100)
            replay.home()

        def new_board(name):
            root = box.scratch / name
            root.mkdir()
            replay.board = rpc(endpoint, "board.open", root=str(root))["board"]

        specs = m9.NOTES + tuple((title, "Overflow fixture", (52 + i % 3 * 208, 345 + i // 3 * 80, 164, 70))
                                 for i, title in enumerate(("Foxtrot", "Golf", "Hotel", "India")))
        notes = [replay.create("note", rect, title=title, markdown=body) for title, body, rect in specs]
        launch("m10-collapse")
        replay.collapse_wheel(notes)
        replay.window.quit()

        new_board("budget-board")
        note = replay.create("note", (1120, 0, 200, 120), title="Alpha", markdown="Ledger entry 101")
        grid = [replay.create("terminal", rect, title=f"T{i + 1}") for i, rect in enumerate(GRID)]
        far = replay.create("terminal", (1500, 224, 256, 210), title="Far")
        launch("m10-budget")
        replay.budget(note, grid, far, sessions, received, zmx)
        replay.window.quit()

        new_board("chrome-board")
        anchor = replay.create("note", (50, 75, 230, 140), title="Chrome ledger", markdown="Board content")
        tile = replay.create("terminal", (425, 75, 360, 200), title="Private shell")
        require(not (config / "chrome-text-size").exists() and not (config / "allow-diagonal-board-scrolling").exists(),
                "expected an untouched private profile")
        launch("m10-chrome")
        replay.pick(anchor, header=True)
        replay.press("ctrl+shift+m")
        replay.shot("chrome-min-dock", lambda im: replay.chrome(im, 100))
        replay.view_command(INCREASE, 100, capture="chrome-min-view-menu", click=False)
        replay.press("Escape", "Escape")
        min_title = replay.restart_sheet(tile, 100, sessions)
        replay.change_chrome(config, DECREASE, 100, 100, changed=False)
        replay.change_chrome(config, INCREASE, 100, 115, key=BIGGER)
        replay.change_chrome(config, INCREASE, 115, 130)
        replay.change_chrome(config, DECREASE, 130, 115, key=SMALLER)
        replay.change_chrome(config, RESET, 115, 100, key=USUAL)
        for old, new in zip(LEVELS, LEVELS[1:]):
            replay.change_chrome(config, INCREASE, old, new)
        replay.change_chrome(config, INCREASE, 150, 150, changed=False)
        replay.preference(config, "chrome-text-size", "150")
        replay.shot("chrome-max-dock", lambda im: replay.chrome(im, 150))
        replay.view_command(DIAGONAL, 150, capture="chrome-max-view-menu", click=False)
        replay.press("Escape")
        replay.view_command(RESET, 150, capture="chrome-max-view-menu-end", click=False)
        replay.press("Escape", "Escape")
        replay.home()
        max_title = replay.restart_sheet(tile, 150, sessions)
        require(max_title > min_title, f"restart title did not grow: {min_title} -> {max_title} pixels")
        replay.window.quit()
        launch("m10-chrome-reopened", scale=150)
        replay.shot("chrome-reopened-at-max", lambda im: replay.chrome(im, 150))
        replay.change_chrome(config, RESET, 150, 100)
        replay.evidence("chrome", mac_levels=LEVELS, restart_title_pixels=[min_title, max_title], persisted_percent=150)
        replay.window.quit()

        if left_out():
            return
        new_board("scroll-board")
        anchor = replay.create("note", (50, 100, 180, 110), title="Scroll anchor", markdown="Fixed canvas marker")
        note = replay.create("note", (355, 100, 365, 210), title="Scrollable ledger",
                             markdown="\n\n".join(f"Ledger row {i:02d}" for i in range(1, 51)))
        x11, pointer = diagonal_display(box, stack, display)
        viewer_env = dict(env, DISPLAY=x11["DISPLAY"])
        viewer_env.pop("XAUTHORITY", None)

        def scroll_viewer(name):
            launch(name, viewer_env=viewer_env, x11=x11)
            pointer.move(replay.window, (840, 120))
            pointer.scroll(10, 10)  # GPUI needs a previous sample of each XI2 valuator.
            quiet(replay.window.process)

        scroll_viewer("m10-diagonal-fresh")
        replay.scroll_pan(pointer, enabled=False, label="diagonal-default-off", tile=anchor)
        replay.space_drag(anchor)
        replay.tile_first(pointer, note, False)
        replay.view_command(DIAGONAL, 100, capture="diagonal-enable-menu")
        replay.preference(config, "allow-diagonal-board-scrolling", "1")
        replay.scroll_pan(pointer, enabled=True, label="diagonal-enabled", tile=anchor)
        replay.tile_first(pointer, note, True)
        replay.window.quit()

        scroll_viewer("m10-diagonal-reopened")
        replay.scroll_pan(pointer, enabled=True, label="diagonal-reopened-enabled", tile=anchor)
        replay.view_command(DIAGONAL, 100, capture="diagonal-disable-menu")
        replay.preference(config, "allow-diagonal-board-scrolling", "0")
        replay.scroll_pan(pointer, enabled=False, label="diagonal-disabled", tile=anchor)
        replay.window.quit()
        replay.evidence("diagonal", input="headless sway virtual pointer through Xwayland XI2", default=False,
                        persisted=True, disabled_again=True, space_drag_delta=[40, 42], tile_first_in_both_modes=True)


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
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)), "M10 behavior on private X11",
               dict(ok=False, frames={}, cases={}, private_terminal={}), "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
