#!/usr/bin/env python3
"""Replay the read-only viewer against a synthetic easld board in a private Xvfb."""

import argparse
from contextlib import ExitStack, contextmanager
import hashlib
from itertools import groupby
import json
import math
import os
from pathlib import Path
import re
import select
import signal
import socket
import subprocess
import tempfile
import threading
import time

from PIL import Image, ImageChops


REVISION = 19
DPI = 96
STAMP = "2025-10-09T08:53:20Z"
MISSING_BOARD = "brd_00000000000000000000"
COLORS = {
    "background": (0x15, 0x18, 0x1e),
    "group": (0x1e, 0x22, 0x29),
    "body": (0x30, 0x36, 0x41),
    "header": (0x3d, 0x45, 0x53),
    "selected": (0xa4, 0xc9, 0xff),
    "error": (0x36, 0x26, 0x2c),
    "drawing": (0x6b, 0x73, 0x80),
    "ink": (0xf0, 0xf2, 0xf6),
    "stale": (0xff, 0xc6, 0x8b),
    "panel": (0x21, 0x26, 0x31),
    "focus": (0x35, 0x4c, 0x68),
}


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def card(id, object_type, frame, z, rev, **props):
    return dict(id=id, type=object_type, frame=dict(zip("xywh", frame)), z=z, rev=rev, props=props)


CARDS = [
    card("obj_front", "question", (344, 248, 360, 220), 40, 8,
         title="Top", question="Does the top tile win?", status="open", archived=False),
    card("obj_group", "group", (96, 80, 632, 412), 900, 3,
         title="Behind the tiles", members=["obj_back", "obj_front"], padding=24),
    card("obj_archived", "question", (740, 150, 134, 120), 80, 9,
         title="Archived question", question="This must stay hidden", status="cancelled", archived=True),
    card("obj_outline", "shape", (410, 318, 240, 82), 80, 6, kind="rect"),
    card("obj_back", "note", (120, 136, 390, 240), 4, 7,
         title="Back note", markdown="A synthetic note for the native viewer proof."),
]


def save_json(path, value):
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def seed(home, root, cards=CARDS, *, stored_root=None):
    board = "brd_" + hashlib.sha256(os.fsencode(root)).hexdigest()[:20]
    boards = home / "boards"
    boards.mkdir(exist_ok=True)
    objects = [dict(o, createdAt=STAMP, updatedAt=STAMP, createdBy={"kind": "user"}) for o in cards]
    save_json(boards / f"{board}.json", dict(format=3, id=board, root=stored_root or str(root),
                                            revision=REVISION, objects=objects))
    return board


def rpc(path, method, *, error=None, **params):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(4)
        client.connect(str(path))
        client.sendall(json.dumps(dict(id=method, method=method, params=params)).encode() + b"\n")
        with client.makefile("rb") as wire:
            line = wire.readline(1 << 20)
    require(line.endswith(b"\n"), f"{method}: missing complete NDJSON reply")
    reply = json.loads(line)
    require(reply.get("id") == method, f"{method}: wrong reply ID")
    if error is not None:
        require(reply.get("ok") is False and reply["error"]["code"] == error, f"{method}: {reply}")
        return
    require(reply.get("ok") is True, f"{method}: {reply}")
    return reply["result"]


def fields(manifest):
    objects = []
    for row in manifest["objects"]:
        o = {key: row[key] for key in ("id", "type", "frame", "rev", "z")}
        o.update({key: row["props"][key] for key in ("archived", "members") if key in row["props"]})
        objects.append(o)
    return dict(board=manifest["board"], root=manifest["root"], revision=manifest["revision"],
                objects=sorted(objects, key=lambda o: o["id"]))


def elapsed(since):
    return round((time.monotonic() - since) * 1000, 1)


def until(label, proc, probe, timeout=10):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        require(proc.poll() is None, f"{label}: process exited with {proc.returncode}")
        try:
            return probe()
        except AssertionError as error:
            last = str(error)
            time.sleep(0.08)
    raise AssertionError(f"{label}: {last}")


class Sandbox:
    def __init__(self, scratch, out):
        self.scratch, self.out = scratch, out
        self.home, self.cwd = scratch / "home", scratch / "cwd"
        runtime = scratch / "runtime"
        for path in (self.home, self.cwd, runtime):
            path.mkdir(mode=0o700)
        self.env = dict(PATH=os.defpath, HOME=str(self.home), TMPDIR=str(scratch), LANG="C.UTF-8",
                        TZ="UTC", XDG_RUNTIME_DIR=str(runtime))
        self.identities = {}

    def normalize(self, text):
        text = text.replace(str(self.scratch), "<scratch>")
        for identity, label in self.identities.items():
            text = text.replace(identity, label)
        return text

    @contextmanager
    def child(self, name, *command, env=None, **options):
        log = self.scratch / f"{name}.log"
        with log.open("wb") as stderr, subprocess.Popen(
            command, cwd=self.cwd, env=self.env if env is None else env,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=stderr, start_new_session=True, **options,
        ) as proc:
            try:
                yield proc, log
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=4)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait()
                if self.out is not None:
                    (self.out / log.name).write_text(self.normalize(log.read_text(errors="replace")),
                                                     encoding="utf-8")

    def run(self, *command, env=None, **options):
        return subprocess.run(command, cwd=self.cwd, env=self.env if env is None else env,
                              capture_output=True, timeout=4, **options)

    @contextmanager
    def daemon(self, name, easld, endpoint):
        with self.child(name, easld, "--home", self.home, "--socket", endpoint,
                        "--own-terminals=false", "--zmx", self.home / "disabled-zmx") as (proc, log):
            def serving():
                require(endpoint.is_socket() and "easld: serving " in log.read_text(), "daemon socket not ready")

            until("daemon startup", proc, serving)
            yield proc

    def x11(self, stack):
        server_auth, client_auth = (self.scratch / name for name in ("server.auth", "client.auth"))
        cookie = os.urandom(16).hex()

        def auth(path, display):
            self.run("xauth", "-q", "-f", path, "source", "-", check=True,
                     input=f"add {display} MIT-MAGIC-COOKIE-1 {cookie}\n".encode())

        # Xvfb reads the cookie from its auth file; clients need a separate record keyed by its display.
        auth(server_auth, ":0")
        read_fd, write_fd = os.pipe()
        with os.fdopen(read_fd, "rb") as ready:
            try:
                stack.enter_context(self.child("xvfb", "Xvfb", "-displayfd", str(write_fd),
                                               "-screen", "0", "1280x880x24", "-dpi", str(DPI), "-noreset",
                                               "-nolisten", "tcp", "-auth", server_auth,
                                               pass_fds=(write_fd,)))
            finally:
                os.close(write_fd)
            require(select.select([ready], [], [], 8)[0], "Xvfb did not report a display")
            number = ready.readline().strip().decode("ascii")
        require(number.isdecimal(), "Xvfb closed without a display number")
        display = f":{number}"
        auth(client_auth, display)
        unauthenticated = dict(self.env, DISPLAY=display, XAUTHORITY=str(self.scratch / "no.auth"))
        probe = self.run("xdotool", "getdisplaygeometry", env=unauthenticated)
        require(probe.returncode != 0, "Xvfb accepted an unauthenticated client")
        icds = sorted(Path("/usr/share/vulkan/icd.d").glob("lvp_icd*.json"))
        require(icds, "lavapipe ICD not found in /usr/share/vulkan/icd.d")
        return dict(self.env, DISPLAY=display, XAUTHORITY=str(client_auth),
                    VK_DRIVER_FILES=str(icds[0]), VK_ICD_FILENAMES=str(icds[0]), LP_NUM_THREADS="2")


class Window:
    def __init__(self, sandbox, env, process):
        self.sandbox, self.env, self.process = sandbox, env, process

        def find():
            result = self.sandbox.run("xdotool", "search", "--onlyvisible", "--pid", str(process.pid), env=env)
            windows = result.stdout.split()
            require(result.returncode == 0 and len(windows) == 1,
                    f"expected one visible viewer window, got {windows}")
            return windows[0].decode("ascii")

        self.id = until("native window", process, find)
        geometry = self.xdo("getwindowgeometry", "--shell", self.id)
        self.width, self.height = (int(re.search(rb"^" + k + rb"=(\d+)$", geometry, re.M)[1])
                                   for k in (b"WIDTH", b"HEIGHT"))
        require((self.width, self.height) == (960, 660), f"unexpected window size {self.width}x{self.height}")
        self.canvas_height = self.height - 44
        self.xdo("windowfocus", "--sync", self.id)

    def xdo(self, *args):
        return self.sandbox.run("xdotool", *map(str, args), env=self.env, check=True).stdout

    def capture(self):
        shot = self.sandbox.run(
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "x11grab", "-draw_mouse", "0",
            "-window_id", self.id, "-video_size", f"{self.width}x{self.height}", "-framerate", "30",
            "-i", self.env["DISPLAY"], "-frames:v", "1", "-threads", "1", "-pix_fmt", "rgb24",
            "-f", "rawvideo", "pipe:1", env=self.env,
        )
        require(shot.returncode == 0, f"capture failed: {shot.stderr.decode(errors='replace').strip()}")
        return Image.frombytes("RGB", (self.width, self.height), shot.stdout)

    def drag(self, start, end):
        self.xdo("mousemove", "--window", self.id, *start, "keydown", "space", "mousedown", 1,
                 "mousemove", "--window", self.id, *end, "mouseup", 1, "keyup", "space")

    def quit(self):
        self.xdo("key", "q")
        require(self.process.wait(timeout=5) == 0, "viewer did not quit cleanly on q")


def match(rgb, color):
    return max(abs(a - b) for a, b in zip(rgb, COLORS[color])) <= 4


def bright_pixels(image, box):
    return sum(min(rgb) >= 125 for rgb in image.crop(box).getdata())


def scene(zoom, anchor=(0, 0), pan=(0, 0), selected=False):
    def project(x, y):
        return tuple(a + (v + o - a) * zoom + d for a, v, o, d in zip(anchor, (x, y), (68, 22), pan))

    def check(image):
        detail = zoom >= 0.5
        samples = {
            "back body": ((220, 260), "body"),
            "front over back and group": ((465, 260), "header" if detail else "body"),
            "front body": ((595, 365), "body"),
            "exposed group": ((270, 405), "group"),
            "archived question area": ((810, 190), "background"),
            "empty canvas": ((820, 350), "background"),
        }
        if zoom == 1:
            samples.update({
                "outline over tile": ((410, 360), "drawing"),
                "right edge inside": ((703, 358), "body"),
                "right edge outside": ((704, 358), "group"),
                "bottom edge inside": ((595, 467), "body"),
                "bottom edge outside": ((595, 468), "group"),
            })
        readings = {}
        for name, (world, color) in samples.items():
            point = tuple(map(round, project(*world)))
            rgb = image.getpixel(point)
            require(match(rgb, color), f"{name} at {point}: got {rgb}, expected {color} {COLORS[color]}")
            readings[name] = dict(at=point, rgb=rgb, expected=color)

        left, top = project(344, 248)
        right, bottom = project(704, 468)
        x, y = math.ceil(left), math.ceil(top)
        label_box = (x + 5, y + 4, math.floor(right) - 4,
                     y + 22 if detail else math.floor(bottom) - 4)
        ink = bright_pixels(image, label_box)
        require(ink >= 8 if detail else ink == 0, f"{zoom:g}x: unexpected tile text ({ink} bright pixels)")
        if zoom == 0.25:
            corner = image.getpixel((math.floor(right) - 1, y))
            require(match(corner, "group"), f"overview corner must show the group underneath, got {corner}")
            for name, origin, width, should_select in (
                ("front", (344, 248), 360, selected), ("back", (120, 136), 390, False),
            ):
                edge_x, edge_y = map(math.floor, project(*origin))
                line = range(edge_x + 12, edge_x + round(width * zoom) - 12)
                outline = max(sum(match(image.getpixel((px, py)), "selected") for px in line)
                              for py in range(edge_y - 1, edge_y + 4))
                require(outline >= len(line) * 0.8 if should_select else outline == 0,
                        f"{name}: unexpected selection outline ({outline}/{len(line)} edge pixels)")
        return dict(zoom=zoom, anchor=anchor, pan=pan, front_selected=selected,
                    title_ink_pixels=ink, samples=readings)

    return check


def frame(window, receipt, name, check, started):
    def probe():
        image = window.capture()
        return image, check(image)

    image, observations = until(name, window.process, probe)
    receipt["frames"][name] = dict(first_verified_capture_ms=elapsed(started), **observations)
    image.save(window.sandbox.out / f"{name}.png")
    return image


def status(log, stats):
    lines = log.read_text(errors="replace").splitlines()
    loads = [line for line in lines if line.startswith("board.get loaded ")]
    failures = [line for line in lines if line.startswith(("board.get failed:", "board stream failed:"))]
    stats.update(board_get_loaded=len(loads), read_failures=len(failures))
    return loads, failures


def prove_canvas(window, receipt, started):
    def act(name, check, *args):
        start = time.monotonic()
        window.xdo(*args)
        frame(window, receipt, name, check, start)

    def pan(name, check, start, end):
        before = time.monotonic()
        window.drag(start, end)
        frame(window, receipt, name, check, before)

    frame(window, receipt, "01-initial-100", scene(1), started)
    center = (window.width / 2, window.canvas_height / 2)
    for name, key, zoom in (("02-10", "1", .1), ("03-25", "2", .25), ("04-50", "3", .5), ("05-100", "4", 1)):
        act(name, scene(zoom, center), "key", key)
    act("06-select-through-shape", scene(.25, center, selected=True), "key", "2", "mousemove", "--window",
        window.id, round(center[0] + (465 + 68 - center[0]) * .25),
        round(center[1] + (350 + 22 - center[1]) * .25), "click", 1)
    act("07-clear-selection", scene(.25, center), "key", "Escape")
    act("08-restore-100", scene(1, center), "key", "4")
    pointer = (156, 520)
    act("09-modified-scroll-off-center", scene(.5, pointer), "mousemove", "--window", window.id, *pointer,
        "keydown", "Control_L", "click", 5, "keyup", "Control_L")
    act("10-modified-scroll-return", scene(1, pointer), "keydown", "Control_L", "click", 4, "keyup", "Control_L")
    act("10b-scroll-pans", scene(1, pan=(0, -48)), "click", 5)
    act("10c-fit-after-scroll", scene(1), "key", "Home")
    pan("11-pan-exact-offset", scene(1, pan=(-72, 41)), (900, 520), (828, 561))

    def culled(image):
        lo_hi = image.crop((4, 4, window.width - 4, window.canvas_height - 4)).getextrema()
        require(all(match(rgb, "background") for rgb in zip(*lo_hi)),
                f"panned canvas is not all backdrop: channel ranges {lo_hi}")
        return dict(pan=(-875, 41), canvas_rgb_ranges=lo_hi)

    pan("12-pan-all-culled", culled, (900, 550), (97, 550))
    pan("13-pan-back-to-offset", scene(1, pan=(-72, 41)), (97, 550), (900, 550))
    act("14-fit-after-drag", scene(1), "key", "Home")
    window.quit()


def prove_wide_fit(box, display, viewer, endpoint, receipt):
    root = box.scratch / "wide"
    root.mkdir()
    cards = [
        card("obj_upper", "note", (-15000, -9000, 1200, 1200), 1, 1, markdown="Upper left"),
        card("obj_lower", "note", (13800, 7800, 1200, 1200), 2, 1, markdown="Lower right"),
    ]
    board = seed(box.home, root, cards)
    require(rpc(endpoint, "board.open", root=str(root)) ==
            dict(board=board, root=str(root), objects=2), "wide board did not open")
    manifest = rpc(endpoint, "board.get", board=board)
    require(fields(manifest) == fields(dict(board=board, root=str(root), revision=REVISION, objects=cards)),
            "wide board manifest differs from fixture")
    stats = receipt["viewers"]["wide"] = {"expected_failures": 0}
    started = time.monotonic()
    with box.child("wide", viewer, "--socket", endpoint, "--board", board, env=display) as (proc, log):
        window = Window(box, display, proc)
        scale = (window.width - 48) / 30000
        require(0 < scale < .1 and 18000 * scale <= window.canvas_height - 48, "wide test geometry")
        center_x, center_y = window.width / 2, window.canvas_height / 2
        left = (round(center_x - 14400 * scale), round(center_y - 8400 * scale))
        right = (round(center_x + 14400 * scale), round(center_y + 8400 * scale))

        def pixels(samples, zoom):
            def check(image):
                for (x, y), color in samples:
                    rgb = image.getpixel((x, y))
                    require(match(rgb, color), f"wide fit at {(x, y)}: got {rgb}, expected {color}")
                return dict(zoom=zoom, samples=samples)
            return check

        fitted = [(left, "body"), (right, "body"), ((12, left[1]), "background")]
        frame(window, receipt, "19-wide-open", pixels(fitted, scale), started)
        started = time.monotonic()
        window.xdo("mousemove", "--window", window.id, *left, "keydown", "Control_L",
                   "click", 5, "keyup", "Control_L")
        window.drag((480, 308), (480, 352))
        moved = [((x, y + 44), "body") for x, y in (left, right)] + [(left, "background")]
        frame(window, receipt, "20-wide-wheel-out-then-pan", pixels(moved, scale), started)
        started = time.monotonic()
        window.xdo("key", "Home")
        frame(window, receipt, "21-wide-home", pixels(fitted, scale), started)
        started = time.monotonic()
        window.xdo("mousemove", "--window", window.id, *left, "keydown", "Control_L",
                   "click", 4, "keyup", "Control_L")
        zoomed = [(left, "body"), ((left[0] + 25, left[1]), "body"),
                  ((left[0] + 47, left[1]), "background"), (right, "background")]
        frame(window, receipt, "22-wide-wheel-in", pixels(zoomed, scale * 2), started)
        window.quit()
        loads, failures = status(log, stats)
        require(len(loads) == 1 and not failures and
                f"board={board} revision={REVISION} objects=2 " in loads[0], "wide snapshot identity")
    receipt["wide_fit"] = dict(revision=REVISION, board_units=[30000, 18000],
                               canvas_pixels=[window.width, window.canvas_height], scale=scale,
                               unchanged=rpc(endpoint, "board.get", board=board) == manifest)
    require(receipt["wide_fit"]["unchanged"], "viewer changed the wide board")


def prove_failures(box, display, viewer, endpoint, board, receipt):
    malformed = box.scratch / "malformed.json"
    malformed.write_text('{"ok":true,"result":\n', encoding="utf-8")
    public_socket = box.scratch / "public.sock"
    with socket.socket(socket.AF_UNIX) as stream:
        stream.bind(str(public_socket))
    public_socket.chmod(0o660)
    cases = [
        ("15-invalid-socket", "--socket", box.scratch / "missing.sock", board, r"connect|no such file"),
        ("16-unavailable-board", "--socket", endpoint, MISSING_BOARD, r"not_found"),
        ("17-malformed-reply", "--reply", malformed, board, r"invalid board.get JSON"),
        ("18-nonprivate-socket", "--socket", public_socket, board, r"requires an absolute, private Unix socket"),
    ]

    def failure_card(image):
        rgb = image.getpixel((40, 34))
        require(match(rgb, "error"), f"expected native failure card, got {rgb}")
        ink = bright_pixels(image, (39, 62, 600, 116))
        require(ink >= 12, "failure card has no visible error detail")
        return dict(card_rgb=rgb, card_ink_pixels=ink)

    cards = []
    for name, flag, source, identity, error in cases:
        stats = receipt["viewers"][name] = {"expected_failures": 1}
        start = time.monotonic()
        with box.child(name, viewer, flag, source, "--board", identity, env=display) as (proc, log):
            try:
                window = Window(box, display, proc)
                shot = frame(window, receipt, name, failure_card, start)
                window.quit()
            finally:
                loads, failures = status(log, stats)
            require(not loads and len(failures) == 1 and re.search(error, failures[0], re.I),
                    f"{name}: wrong error diagnostic: {loads + failures}")
            stats["diagnostic"] = box.normalize(failures[0])
        crop = shot.crop((39, 62, 600, 116))
        require(all(ImageChops.difference(crop, prior).getbbox() for prior in cards),
                f"{name}: failure card did not show a distinct message")
        cards.append(crop)


class LiveWire:
    """Forward the viewer's NDJSON unchanged, except for one gated reply and labeled negative events."""

    def __init__(self, path, upstream):
        self.path, self.upstream = path, upstream
        self.lock = threading.Lock()
        self.stop = threading.Event()
        self.trace = []
        self.connection = 0
        self.client = None
        self.armed = False
        self.held = None
        self.failure = None

    def __enter__(self):
        self.listener = socket.socket(socket.AF_UNIX)
        self.listener.bind(str(self.path))
        self.path.chmod(0o600)
        self.listener.listen()
        self.listener.settimeout(0.1)
        self.thread = threading.Thread(target=self.serve)
        self.thread.start()
        return self

    def __exit__(self, exc_type, _exc, _traceback):
        self.stop.set()
        self.thread.join(timeout=4)
        self.listener.close()
        if exc_type is None:
            require(not self.thread.is_alive(), "private forwarder did not stop")
            self.records()

    def serve(self):
        try:
            while not self.stop.is_set():
                try:
                    client, _ = self.listener.accept()
                except socket.timeout:
                    continue
                with client, socket.socket(socket.AF_UNIX) as upstream:
                    with self.lock:
                        self.connection += 1
                        self.trace.append((self.connection, "connect", {}))
                    upstream.settimeout(1)
                    upstream.connect(str(self.upstream))
                    client.settimeout(1)
                    with self.lock:
                        self.client = client
                    self.relay(client, upstream)
                    with self.lock:
                        self.client = None
        except (OSError, ValueError, AssertionError, KeyError) as error:
            with self.lock:
                self.failure = error

    def relay(self, client, upstream):
        buffers = {client: bytearray(), upstream: bytearray()}
        pending = {}
        while not self.stop.is_set():
            for source in select.select([upstream, client], [], [], 0.08)[0]:
                chunk = source.recv(65536)
                if not chunk:
                    return
                buf = buffers[source]
                buf.extend(chunk)
                while (end := buf.find(b"\n")) != -1:
                    line = bytes(buf[:end + 1])
                    del buf[:end + 1]
                    payload = json.loads(line)
                    with self.lock:
                        if source is client:
                            pending[payload["id"]] = payload["method"]
                            self.trace.append((self.connection, "request", payload))
                            upstream.sendall(line)
                        elif "event" in payload:
                            client.sendall(line)
                            self.trace.append((self.connection, "event", payload))
                        else:
                            method = pending.pop(payload["id"])
                            if self.armed and method == "board.get":
                                self.armed = False
                                self.held = (line, payload)
                                self.trace.append((self.connection, "held", payload))
                            else:
                                client.sendall(line)
                                self.trace.append((self.connection, "reply", payload))

    def records(self):
        with self.lock:
            require(self.failure is None, f"private forwarder: {self.failure}")
            return self.trace[:]

    def gate_next_snapshot(self):
        with self.lock:
            require(not self.armed and self.held is None, "snapshot gate already in use")
            self.armed = True

    def release(self):
        with self.lock:
            require(self.held is not None, "no actual host reply to release")
            line, payload = self.held
            self.client.sendall(line)
            self.trace.append((self.connection, "reply", payload))
            self.held = None

    def inject_negative(self, label, event):
        with self.lock:
            self.client.sendall(json.dumps(event).encode() + b"\n")
            self.trace.append((self.connection, "negative", label))


def footer(window, image, stale=False):
    status_line = image.crop((8, window.canvas_height, window.width - 8, window.canvas_height + 23))
    stale_ink = normal_ink = 0
    for rgb in status_line.getdata():
        if match(rgb, "stale"):
            stale_ink += 1
        elif match(rgb, "ink"):
            normal_ink += 1
    if stale:
        require(stale_ink >= 4, "no stale status ink in footer")
    else:
        require(normal_ink >= 4 and stale_ink == 0, "wrong footer ink for a current view")
    return dict(expected_stale=stale, normal_ink_pixels=normal_ink,
                stale_ink_pixels=stale_ink)


def prove_live(box, display, viewer, easld, endpoint, daemon, manifest, receipt):
    board, root = manifest["board"], manifest["root"]
    proxy = box.scratch / "viewer.sock"
    stats = receipt["viewers"]["live"] = {}
    live = receipt["live"] = {"revisions": {"initial": manifest["revision"]}}
    events = {"object.created", "object.updated", "object.deleted", "board.closed", "board.opened"}
    x, width, height = 756, 156, 112
    original, intermediate, final, offline = 120, 250, 402, 294

    def at(y):
        return dict(x=x, y=y, w=width, h=height)

    def sample(stage, previous, tile=None, absent=None):
        current = rpc(endpoint, "board.get", board=board)
        require(current["board"] == board and current["root"] == root and current["revision"] > previous["revision"],
                f"{stage}: explicit board did not advance")
        objects = {row["id"]: row for row in current["objects"]}
        if tile is not None:
            row = objects[tile["id"]]
            require(all(row[key] == tile[key] for key in ("type", "frame", "rev")) and
                    row["props"].get("archived") == tile["props"].get("archived"), f"{stage}: v2 result differs from board.get")
        if absent is not None:
            require(absent not in objects, f"{stage}: deleted object present in board.get")
        live["revisions"][stage] = current["revision"]
        return current

    started = time.monotonic()
    with LiveWire(proxy, endpoint) as wire, box.child(
        "live", viewer, "--socket", proxy, "--board", board, env=display,
    ) as (proc, log):
        window = Window(box, display, proc)

        def show(name, current, tile_y=None, selected=False, gaps=(), stale=False,
                 pan=(-64, 0), zoom=1, screen_pan=(0, 0)):
            def check(image):
                offset_x, offset_y = 68 + pan[0], 22 + pan[1]
                points = [((220, 260), "body"), ((736, 420), "background")]
                if zoom == 1:
                    points.extend([((727, 420), "group"), ((728, 420), "background")])
                points.extend(((x + width // 2, y + height // 2), "background") for y in gaps)
                if tile_y is not None:
                    mid_x, mid_y = x + width // 2, tile_y + height // 2
                    step = 1 if zoom == 1 else 4
                    border = "selected" if selected else "body"
                    points.extend([
                        ((x - step, mid_y), "background"), ((x + step - 1, mid_y), border),
                        ((mid_x, mid_y), "body"), ((x + width - step, mid_y), border),
                        ((x + width + step - 1, mid_y), "background"),
                        ((mid_x, tile_y + height + step - 1), "background"),
                    ])
                    outline = 0
                    if zoom == 1:
                        edge = range(x + 12, x + width - 12)
                        outline = max(sum(match(image.getpixel((px + offset_x, py + offset_y)), "selected") for px in edge)
                                      for py in range(tile_y, tile_y + 4))
                        require(outline >= len(edge) * .8 if selected else outline == 0,
                                f"stable-ID selection outline: {outline}/{len(edge)} edge pixels")
                else:
                    outline = 0
                samples = []
                for (px, py), color in points:
                    point = (round(480 + (px + offset_x - 480) * zoom) + screen_pan[0],
                             round(308 + (py + offset_y - 308) * zoom) + screen_pan[1])
                    rgb = image.getpixel(point)
                    require(match(rgb, color), f"live canvas at {point}: got {rgb}, wanted {color}")
                    samples.append(dict(at=point, rgb=rgb, expected=color))
                revision = current["revision"]
                require(re.search(rf"^board.get loaded board={board} revision={revision} objects={len(current['objects'])} "
                                  r"elapsed_ms=\d+(?:\.\d+)?$", log.read_text(), re.M),
                        f"no viewer load diagnostic for revision {revision}")
                return dict(**footer(window, image, stale), revision=revision, pan=pan, zoom=zoom,
                            screen_pan=screen_pan, samples=samples, selected_edge_pixels=outline)

            return frame(window, receipt, name, check, started)

        def requests(records=None):
            return [row for row in (wire.records() if records is None else records) if row[1] == "request"]

        def quiet(label, expected=None):
            before = len(requests()) if expected is None else expected
            time.sleep(0.55)
            require(len(requests()) == before, f"{label}: unexpected viewer traffic")

        def click_tile(y):
            window.xdo("mousemove", "--window", window.id, x + 4 + width // 2, y + 22 + height // 2, "click", 1)

        show("23-live-start", manifest, pan=(0, 0), gaps=(original,))
        quiet("idle live board", 2)
        started = time.monotonic()
        window.xdo("key", "Right")
        show("24-live-key-pan", manifest, gaps=(original,))

        started = time.monotonic()
        tile = rpc(endpoint, "object.create", board=board, type="question", frame=at(original), props={
            "question": "Live replay question", "asker": {"name": "Replay"},
            "options": [{"id": "a", "label": "Yes"}, {"id": "b", "label": "No"}], "keep": True,
        })["object"]
        tile_id = tile["id"]
        box.identities[tile_id] = "<question>"
        require(tile["type"] == "question" and tile["frame"] == at(original) and tile["props"]["status"] == "open",
                "wrong v2 question creation result")
        created = sample("create", manifest, tile)
        show("25-live-created", created, tile_y=original, gaps=(final,))
        started = time.monotonic()
        click_tile(original)
        show("26-live-selected", created, tile_y=original, selected=True)

        def move(tile, y):
            moved = rpc(endpoint, "object.update", id=tile_id, rev=tile["rev"], frame={"y": y})["object"]
            require(moved["id"] == tile_id and moved["frame"] == at(y) and moved["rev"] > tile["rev"],
                    "move failed to preserve object identity, advance rev, or set position")
            return moved

        started = time.monotonic()
        race_start = len(wire.records())
        wire.gate_next_snapshot()
        tile = move(tile, intermediate)
        head = sample("held_move", created, tile)

        def held():
            replies = [payload for _, kind, payload in wire.records()[race_start:] if kind == "held"]
            require(len(replies) == 1 and replies[0]["result"]["revision"] == head["revision"],
                    "gate did not intercept the real intermediate board.get reply")

        until("live sampled reply", proc, held, timeout=3)
        for y in (290, 330, 365, final):
            tile = move(tile, y)
        moved = sample("final_move", head, tile)

        def final_event():
            overlap = [payload for _, kind, payload in wire.records()[race_start:] if kind == "event"]
            require(len(overlap) == 5 and all(event["event"] == "object.updated" and
                    event["board"] == board and event["data"]["id"] == tile_id for event in overlap) and
                    overlap[-1]["data"]["rev"] == tile["rev"], "actual move burst did not reach the viewer before stale reply")
            require(len(requests(wire.records()[race_start:])) == 1, "more than one in-flight board.get")

        until("live move events delivered", proc, final_event, timeout=2)
        race_reads = len(requests())
        wire.release()
        show("27-live-race-caught-up-selected", moved, tile_y=final, selected=True, gaps=(original, intermediate))
        quiet("coalesced burst", race_reads + 1)
        raced = wire.records()[race_start:]
        live["gated_burst"] = dict(host_events=5, reads=len(requests(raced)), sampled_revisions=[
            payload["result"]["revision"] for _, kind, payload in raced if kind == "reply"
        ], last_event_before_stale_reply=True)
        require(live["gated_burst"]["sampled_revisions"] == [head["revision"], moved["revision"]],
                "burst did not pull the intermediate and final host revisions")

        started = time.monotonic()
        # Use text without viewer shortcuts so the camera and selection stay put.
        window.xdo("type", "--clearmodifiers", "--delay", 4, "sample text")
        show("28-live-typing-read-only", moved, tile_y=final, selected=True)
        require(rpc(endpoint, "board.get", board=board) == moved, "typing changed a tile or board revision")
        live["typing_unchanged"] = True

        started = time.monotonic()
        archived_tile = rpc(endpoint, "object.update", id=tile_id, rev=tile["rev"], frame=at(final),
                            props={"status": "cancelled", "archived": True})["object"]
        require(archived_tile["id"] == tile_id and archived_tile["rev"] > tile["rev"] and
                archived_tile["props"]["status"] == "cancelled" and archived_tile["props"]["archived"] is True,
                "wrong v2 archive result")
        archived = sample("archive", moved, archived_tile)
        show("29-live-archive-hidden", archived, gaps=(final,))
        started = time.monotonic()
        tile = rpc(endpoint, "object.update", id=tile_id, rev=archived_tile["rev"], props={"archived": False})["object"]
        require(tile["id"] == tile_id and tile["frame"] == at(final) and tile["props"]["archived"] is False,
                "unarchiving did not bring back the exact tile")
        visible = sample("unarchive", archived, tile)
        show("30-live-unarchive-selection-cleared", visible, tile_y=final)
        started = time.monotonic()
        click_tile(final)
        show("31-live-reselected", visible, tile_y=final, selected=True)
        started = time.monotonic()
        require(rpc(endpoint, "object.delete", id=tile_id) == {}, "wrong v2 delete result")
        rpc(endpoint, "object.get", id=tile_id, error="not_found")
        deleted = sample("delete", visible, absent=tile_id)
        last_live = show("32-live-deleted", deleted, gaps=(final,))
        window.xdo("type", "--clearmodifiers", "--delay", 4, "deleted tile")
        require(rpc(endpoint, "board.get", board=board) == deleted, "typing after deletion changed another tile")

        count = len(requests())
        other_root = box.scratch / "elsewhere"
        other_root.mkdir()
        other_board = rpc(endpoint, "board.open", root=str(other_root), select=True)
        other = other_board["board"]
        box.identities[other] = "<other-board>"
        require(other != board and other_board["root"] == str(other_root), "writer did not open another real board")
        other_tile = rpc(endpoint, "object.create", board=other, type="note", frame=at(final),
                         props={"markdown": "Other board, never followed"})["object"]
        box.identities[other_tile["id"]] = "<other-note>"
        require(rpc(endpoint, "board.get", board=other)["objects"][0]["id"] == other_tile["id"],
                "writer did not mutate the other real board")
        wire.inject_negative("wrong-board object event", dict(event="object.created", board=other, data=other_tile))
        wire.inject_negative("unknown event on selected board", dict(event="proof.unknown", board=board, data={}))
        quiet("activity on other board and injected negatives", count)
        started = time.monotonic()
        unaffected = show("33-live-negatives-ignored", deleted, gaps=(final,))
        require(ImageChops.difference(last_live, unaffected).getbbox() is None, "unrelated activity changed the viewer")

        started = time.monotonic()
        window.xdo("key", "3")
        last_live = show("33b-live-zoom-before-close", deleted, gaps=(final,), zoom=.5)

        started = time.monotonic()
        require(rpc(endpoint, "board.close", board=board) == dict(board=board, root=root, kept=[], ended=[]),
                "wrong v2 board.close result")
        rpc(endpoint, "board.get", board=board, error="not_found")
        closed = show("34-live-board-closed", deleted, stale=True, gaps=(final,), zoom=.5)
        started = time.monotonic()
        require(rpc(endpoint, "board.open", root=root) == dict(board=board, root=root, objects=len(deleted["objects"])),
                "writer did not reopen the exact board")
        reopened = show("35-live-board-reopened", deleted, gaps=(final,), zoom=.5)
        require(ImageChops.difference(last_live, reopened).getbbox() is None, "reopen changed stable canvas/footer")
        quiet("idle after reopen")
        require(sum(kind == "connect" for _, kind, _ in wire.records()) == 1, "reopen replaced the original subscription")

        started = time.monotonic()
        daemon.kill()
        require(daemon.wait(timeout=4) == -signal.SIGKILL, "scratch easld did not exit uncleanly")
        stale = show("36-live-daemon-disconnected", deleted, stale=True, gaps=(final,), zoom=.5)
        canvas_box = (0, 0, window.width, window.canvas_height)
        for prior in (closed, stale):
            require(ImageChops.difference(last_live.crop(canvas_box), prior.crop(canvas_box)).getbbox() is None,
                    "stale status did not keep the last canvas")
        footer_box = (0, window.canvas_height, window.width, window.height)
        require(ImageChops.difference(closed.crop(footer_box), stale.crop(footer_box)).getbbox() is not None,
                "close and disconnect show the same footer")
        count = len(requests())
        saved = box.home / "boards" / f"{board}.json"
        require(json.loads(saved.read_text())["revision"] == deleted["revision"],
                "pre-crash board revision was not saved")
        require(seed(box.home, Path(root)) == board, "restored fixture changed the board ID")
        with box.daemon("easld-restart", easld, endpoint):
            require(rpc(endpoint, "system.ping") == {"version": 2, "app": "easl"}, "restarted host is not v2")
            rpc(endpoint, "board.get", board=board, error="not_found")
            rpc(endpoint, "board.open", root=str(other_root), select=True)
            require(rpc(endpoint, "board.open", root=root) == dict(board=board, root=root, objects=len(deleted["objects"])),
                    "writer did not reopen the exact board after restart")
            restored = rpc(endpoint, "board.get", board=board)
            require(restored == manifest, "restarted daemon did not load the older fixture")
            require(rpc(endpoint, "board.get")["board"] == other, "restarted host has no competing default board")
            note = rpc(endpoint, "object.create", board=board, type="note", frame=at(offline),
                       props={"markdown": "Created while viewer disconnected"})["object"]
            box.identities[note["id"]] = "<offline-note>"
            require(note["type"] == "note" and note["frame"] == at(offline), "wrong v2 offline note result")
            latest = sample("while_disconnected", restored, note)
            require(latest["revision"] < deleted["revision"], "retry fixture did not reset the revision")
            quiet("no automatic retry after daemon restart", count)
            show("37-live-stale-after-daemon-restart", deleted, stale=True, gaps=(offline,), zoom=.5)
            started = time.monotonic()
            window.xdo("key", "r")
            show("38-live-manual-retry", latest, tile_y=offline, zoom=.5)
            quiet("idle after explicit retry", count + 2)
            started = time.monotonic()
            window.xdo("key", "Down")
            show("39-live-retry-kept-keyboard", latest, tile_y=offline, zoom=.5, screen_pan=(0, -64))
            window.quit()
            require(rpc(endpoint, "board.get", board=board) == latest, "viewer wrote to board after retry")

        records = wire.records()
        by_connection = {}
        for connection, _, request in requests(records):
            method, params = request["method"], request["params"]
            require(method in {"events.subscribe", "board.get"} and params["board"] == board,
                    f"viewer sent an unauthorized or non-explicit request: {request}")
            if method == "events.subscribe":
                require(set(params) == {"board", "events"} and len(params["events"]) == len(events) and
                        set(params["events"]) == events, "viewer did not subscribe to exactly the live board events")
            else:
                require(params == {"board": board}, "board.get did not name only the exact board")
            by_connection.setdefault(connection, []).append(method)
        require(by_connection == {1: ["events.subscribe"] + ["board.get"] * 8, 2: ["events.subscribe", "board.get"]} and
                sum(kind == "connect" for _, kind, _ in records) == 2,
                f"unexpected traffic across original stream and manual retry: {by_connection}")
        for connection in by_connection:
            opening = [(kind, payload) for link, kind, payload in records if link == connection][:4]
            require([kind for kind, _ in opening] == ["connect", "request", "reply", "request"] and
                    opening[2][1]["id"] == opening[1][1]["id"] and opening[2][1]["ok"] is True,
                    "viewer did not wait for the real subscription ACK before snapshot")
        host_events = [(connection, payload) for connection, kind, payload in records if kind == "event"]
        require(all(connection == 1 and payload["board"] == board for connection, payload in host_events),
                "host subscription delivered unrelated or unexpected events")
        require([payload["event"] for _, payload in host_events] == [
            "object.created", *(["object.updated"] * 7), "object.deleted", "board.closed", "board.opened",
        ], "missing or unexpected genuine host object/lifecycle events")
        live.update(requests_by_connection=by_connection,
                    genuine_host_events=[payload["event"] for _, payload in host_events],
                    injected_negative_events=[label for _, kind, label in records if kind == "negative"],
                    idle_observation_ms=550, requests_during_idle=0, unrelated_board_unchanged_view=True,
                    reopened_on_same_subscription=True, competing_default_on_retry=True,
                    same_window_after_retry=True, unclean_daemon_exit=True)
        loads, failures = status(log, stats)
        loaded_revisions = [int(re.search(r" revision=(\d+) ", line)[1]) for line in loads]
        require(loaded_revisions[:-1] == sorted(loaded_revisions[:-1]) and
                loaded_revisions[-2:] == [deleted["revision"], latest["revision"]],
                "viewer did not advance within the first connection and rebaseline on retry")
        require(len(failures) == 1 and re.search(r"unexpected end of file|connection reset", failures[0], re.I),
                f"expected only the scratch disconnect diagnostic: {failures}")
        stats["disconnect_diagnostic"] = box.normalize(failures[0])
        live["loaded_revisions"] = loaded_revisions


def prove_capture(box, display, viewer, endpoint, manifest, receipt):
    require(not endpoint.exists(), "offline capture must not have a running daemon")
    captured = box.scratch / "valid.ndjson"
    captured.write_text(json.dumps(dict(id="easl-viewer-board", ok=True, result=manifest)) + "\n", encoding="utf-8")
    stats = receipt["viewers"]["capture"] = {"expected_failures": 0}
    started = time.monotonic()
    with box.child("capture", viewer, "--reply", captured, "--board", manifest["board"], env=display) as (proc, log):
        window = Window(box, display, proc)

        def captured_scene(image):
            return dict(**scene(1)(image), **footer(window, image))

        shot = frame(window, receipt, "40-offline-captured", captured_scene, started)
        footer_box = (0, window.canvas_height, window.width, window.height)
        with Image.open(box.out / "23-live-start.png") as original:
            require(ImageChops.difference(original.crop(footer_box), shot.crop(footer_box)).getbbox(),
                    "offline capture did not show a distinct footer")
        window.quit()
        _, failures = status(log, stats)
        require(not failures, f"valid offline capture failed: {failures}")
    receipt["offline_capture"] = dict(daemon_absent=True, revision=manifest["revision"])


def prove(box, viewer, easld, receipt):
    root = box.scratch / "board"
    root.mkdir()
    endpoint = box.scratch / "easl.sock"
    board = seed(box.home, root)
    box.identities[board] = "<board>"
    with ExitStack() as stack:
        daemon = stack.enter_context(box.daemon("easld", easld, endpoint))
        ping = rpc(endpoint, "system.ping")
        require(ping == {"version": 2, "app": "easl"}, f"expected easld API v2: {ping}")
        opened = rpc(endpoint, "board.open", root=str(root))
        require(opened == dict(board=board, root=str(root), objects=len(CARDS)), f"wrong board.open result: {opened}")
        expected = fields(dict(board=board, root=str(root), revision=REVISION, objects=CARDS))
        start = time.monotonic()
        manifest = rpc(endpoint, "board.get", board=board)
        board_get_ms = elapsed(start)
        actual = fields(manifest)
        receipt["api"] = dict(protocol=ping["version"], before_board_get_ms=board_get_ms,
                              board_open=json.loads(box.normalize(json.dumps(opened))),
                              expected=json.loads(box.normalize(json.dumps(expected))),
                              actual=json.loads(box.normalize(json.dumps(actual))))
        require(expected == actual, "board.get differs from the synthetic fixture; see receipt.json")
        display = box.x11(stack)
        receipt["isolation"] = {"private_x11_auth_required": True, "lavapipe": True, "owned_terminals": False}
        stats = receipt["viewers"]["board"] = {"expected_failures": 0}
        start = time.monotonic()
        with box.child("viewer", viewer, "--socket", endpoint, "--board", board, env=display) as (proc, stderr):
            try:
                prove_canvas(Window(box, display, proc), receipt, start)
            finally:
                loads, failures = status(stderr, stats)
            require(len(loads) == 1 and not failures, f"expected one successful viewer load: {loads + failures}")
            load = re.fullmatch(rf"board.get loaded board={board} revision={REVISION} objects={len(CARDS)}"
                                r" elapsed_ms=(\d+(?:\.\d+)?)", loads[0])
            require(load, f"wrong viewer load diagnostic: {loads[0]}")
            stats["viewer_board_get_ms"] = float(load[1])
        prove_failures(box, display, viewer, endpoint, board, receipt)
        start = time.monotonic()
        after = rpc(endpoint, "board.get", board=board)
        receipt["api"].update(after_board_get_ms=elapsed(start), unchanged=after == manifest)
        require(after == manifest, "viewer changed the board")
        require(not any((box.home / "zmx").glob("*")), "daemon created terminal session files")
        prove_wide_fit(box, display, viewer, endpoint, receipt)
        prove_live(box, display, viewer, easld, endpoint, daemon, manifest, receipt)
        prove_capture(box, display, viewer, endpoint, manifest, receipt)
        require(not any((box.home / "zmx").glob("*")), "live replay created terminal session files")


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def capture_set(box, viewer, easld, out):
    import tomllib

    desktop = Path(__file__).resolve().parents[1]
    cargo = tomllib.loads((desktop / "Cargo.toml").read_text())
    toolchain = tomllib.loads((desktop / "rust-toolchain.toml").read_text())
    result = dict(schema_version=1, api_version=2, dpi=DPI, scale=1,
                  backend="x11/xvfb/lavapipe", pins=dict(
                      gpui=cargo["dependencies"]["gpui"]["rev"], rust=toolchain["toolchain"]["channel"]),
                  executable_sha256={"easl-desktop": sha256(viewer), "easld": sha256(easld)}, screens=[])
    root = box.scratch / "board"
    root.mkdir()
    endpoint = box.scratch / "easl.sock"
    board = seed(box.home, root, stored_root=root.name)
    box.identities[board] = "<board>"
    fixture = json.loads((box.home / "boards" / f"{board}.json").read_text())
    # The daemon derives its routing ID from the private directory; it is not fixture identity.
    fixture["id"] = "viewer-capture-v1"
    result["fixture"] = dict(id=fixture["id"], format=fixture["format"], root=fixture["root"],
                             sha256=hashlib.sha256(json.dumps(fixture, sort_keys=True).encode()).hexdigest())
    front_id = "obj_front"

    def opened():
        require(rpc(endpoint, "system.ping") == {"version": 2, "app": "easl"}, "expected easld API v2")
        require(rpc(endpoint, "board.open", root=str(root)) == dict(board=board, root=str(root), objects=len(CARDS)),
                "easld did not open the capture fixture")
        return rpc(endpoint, "board.get", board=board)

    def front(snapshot):
        return next(o for o in snapshot["objects"] if o["id"] == front_id)

    def move(snapshot, x, y):
        row = front(snapshot)
        updated = rpc(endpoint, "object.update", id=front_id, rev=row["rev"], frame=dict(x=x, y=y))["object"]
        current = rpc(endpoint, "board.get", board=board)
        require(current["revision"] > snapshot["revision"] and updated["rev"] > row["rev"] and
                front(current) == updated and updated["frame"] == dict(row["frame"], x=x, y=y),
                "host did not advance the fixture and move the foreground tile")
        return current

    with ExitStack() as stack:
        display, viewer_env = software_display(box, stack)
        proxy = box.scratch / "viewer.sock"
        wire = stack.enter_context(LiveWire(proxy, endpoint))
        with box.daemon("easld", easld, endpoint):
            initial = opened()
            require(fields(initial) == fields(dict(board=board, root=str(root), revision=REVISION, objects=CARDS)),
                    "easld did not load the expected format-3 board")
            proc, log = stack.enter_context(box.child("viewer", viewer, "--socket", proxy, "--board", board,
                                                      env=viewer_env))
            window = Window(box, display, proc)
            canvas = (0, 0, window.width, window.canvas_height)
            badge = (0, window.canvas_height, 112, window.canvas_height + 23)
            live_badge = None
            back = next(o["frame"] for o in initial["objects"] if o["id"] == "obj_back")

            def shot(name, snapshot, action, zoom=1, offset=(68, 22), selected=False, stale_from=None):
                row = front(snapshot)
                revision = snapshot["revision"]

                def probe():
                    image = window.capture()
                    require(f"board.get loaded board={board} revision={revision} objects={len(CARDS)} " in log.read_text(),
                            f"viewer did not load revision {revision}")
                    tile = row["frame"]
                    # Sample the two silhouettes and the foreground selection edge without naming any colors.
                    def pixel(x, y):
                        return image.getpixel((round(x * zoom + offset[0]), round(y * zoom + offset[1])))

                    mid_y = tile["y"] + .75 * tile["h"]
                    right = tile["x"] + tile["w"]
                    bottom = tile["y"] + tile["h"]
                    step = 1 / zoom
                    require(pixel(back["x"] - 3 * step, back["y"] + back["h"] / 2) !=
                            pixel(back["x"] + 3 * step, back["y"] + back["h"] / 2),
                            "back tile is not at the expected camera checkpoint")
                    body = pixel(right - 4 * step, mid_y)
                    require(body != pixel(right + 3 * step, mid_y),
                            "foreground tile is not at the expected horizontal camera checkpoint")
                    require(pixel(right - 12 * step, bottom - 4 * step) == body !=
                            pixel(right - 12 * step, bottom + 3 * step),
                            "foreground tile is not at the expected vertical camera checkpoint")
                    require((pixel(right - step, mid_y) != body) == selected,
                            "foreground selection edge is in the wrong state")
                    if live_badge is not None:
                        changed = ImageChops.difference(image.crop(badge), live_badge).getbbox() is not None
                        require(changed == (stale_from is not None), "viewer status did not reach the expected state")
                    if stale_from is not None:
                        require("board stream failed:" in log.read_text() and
                                ImageChops.difference(image.crop(canvas), stale_from.crop(canvas)).getbbox() is None,
                                "disconnect did not keep the displayed board")
                    return image

                image = until(name, proc, probe)
                path = out / f"{name}.png"
                image.save(path)
                result["screens"].append(dict(id=name, file=path.name, width=image.width, height=image.height,
                                              sha256=sha256(path), action=action, revision=revision,
                                              camera=dict(zoom=zoom, offset_px=offset),
                                              selected=front_id if selected else None,
                                              status="disconnected" if stale_from is not None else "live",
                                              foreground=dict(id=front_id, rev=row["rev"], frame=row["frame"])))
                return image

            live_badge = shot("01-fit", initial, "open live board and fit").crop(badge)
            window.xdo("key", "3")
            shot("02-detail", initial, "3: zoom to 50%", .5, (274, 165))
            window.xdo("key", "2", "mousemove", "--window", window.id, 493, 324, "click", 1)
            shot("03-overview-selected", initial, "2: zoom to 25%; click foreground", .25, (377, 236.5), selected=True)
            window.xdo("key", "Escape", "4", "Right")
            edited = move(initial, 430, 370)
            panned = (4, 22)
            live = shot("04-live-panned", edited, "Escape, 4, Right; host moves foreground", offset=panned)
        shot("05-disconnected-retry", edited, "stop private daemon", offset=panned, stale_from=live)
        with box.daemon("easld-restart", easld, endpoint):
            restored = opened()
            require(fields(restored) == fields(edited), "restarted host did not restore the live edit")
            latest = move(restored, 560, 110)
            require(sum(kind == "connect" for _, kind, _ in wire.records()) == 1, "viewer retried without R")
            window.xdo("key", "r")
            shot("06-live-after-retry", latest, "restart host; host moves foreground; R: retry", offset=panned)
            window.quit()
            require(rpc(endpoint, "board.get", board=board) == latest, "viewer changed the recovered board")

        requests = []
        for link, kind, payload in wire.records():
            if kind == "request":
                require(payload["params"]["board"] == board, "viewer request did not name the synthetic board")
                requests.append((link, payload["method"]))
        require(requests == [(1, "events.subscribe"), (1, "board.get"), (1, "board.get"),
                             (2, "events.subscribe"), (2, "board.get")],
                "expected only explicit read-only traffic on the original subscription and manual retry")
        require(not any((box.home / "zmx").glob("*")), "capture created terminal session files")
    require(result["executable_sha256"] == {"easl-desktop": sha256(viewer), "easld": sha256(easld)},
            "a supplied executable changed during capture")
    return result


def software_display(box, stack):
    """A private display with software rendering, and the viewer's environment on it."""
    display = dict(box.x11(stack), LIBGL_ALWAYS_SOFTWARE="1")
    if library_dir := os.environ.get("EASL_CAPTURE_VIEWER_LIB_DIR"):
        library_dir = Path(library_dir)
        require(library_dir.is_absolute() and library_dir.is_dir(),
                "EASL_CAPTURE_VIEWER_LIB_DIR must name an absolute library directory")
        return display, dict(display, LD_LIBRARY_PATH=str(library_dir))
    return display, display


def ask(id, frame, question, options, recommended=None, **props):
    """An open question; each option is (id, label, why or None)."""
    if recommended is not None:
        props["recommended"] = recommended
    return card(id, "question", frame, 2, 1, question=question, status="open", **props,
                options=[dict(id=key, label=label, **({"why": why} if why else {})) for key, label, why in options])


DRAWER_CONTEXT = [
    {"object": "obj_builder"},
    {"object": "obj_missing"},
    {"url": "https://example.com/releases/drawer/context/check-the-live-render"},
    {"path": "clients/desktop/tests/documents/long-context-reference.md", "lines": {"start": 12, "end": 29}},
]


DRAWER_CARDS = [
    card("obj_builder", "terminal", (0, 0, 360, 240), 1, 1, title="Builder",
         agent={"kind": "fixture", "model": "fixture/model"}),
    ask("obj_ship", (0, 300, 460, 344), "Ship the drawer?",
        [("now", "Ship now", "The fix is small and green"), ("later", "After the freeze", "Friday is the cutoff"),
         ("never", "Never", None)], "now", asker={"tile": "obj_builder"},
        context=DRAWER_CONTEXT),
    ask("obj_badge", (600, 300, 460, 294), "Pick the badge color?",
        [("accent", "Accent blue", None), ("muted", "Muted grey", None)], "muted",
        asker={"name": "cos", "host": "mini"}, expiresAt="2999-02-30T00:00:00Z"),
    ask("obj_archive", (0, 700, 460, 244), "Archive the old tiles?", [("archive", "Archive", None)],
        asker={"name": "Janitor"}),
    ask("obj_merge", (600, 700, 460, 294), "Merge #31 before the perf lane lands on main?",
        [("yes", "Yes, merge it now while every check is green and the diff is small",
          "Every check passed on the last full run of the suite"), ("no", "No", None)], "yes",
        asker={"name": "Reviewer"}, expiresAt="2999-01-01T00:00:00.125-05:30",
        context=[{"path": "ignored", "lines": {"start": 4, "end": 2}}, *DRAWER_CONTEXT]),
    *(ask(f"obj_later_{n}", (600 * (n % 2), 1100 + 300 * n, 460, 194), f"Later question {n}?",
          [("ok", "Okay", None)], asker={"name": "Queue"}) for n in range(1, 7)),
]
# What the highlighted row must show: per option (recommended, why), then whether an expiry follows.
DRAWER_DETAIL = {
    "obj_ship": ([(True, True), (False, True), (False, False)], False),
    "obj_badge": ([(False, False), (True, False)], False),
    "obj_archive": ([(False, False)], False),
    "obj_merge": ([(True, True), (False, False)], True),
    "later": ([(False, False)], False),
}


def ends_with_ellipsis(image, bounds):
    ink = image.crop(bounds)
    columns = [{y for y in range(ink.height) if min(ink.getpixel((x, y))) >= 105}
               for x in range(ink.width)]
    marks = [set().union(*rows) for inked, rows in groupby(columns, bool) if inked]
    if len(marks) < 3:
        return False
    dots = set.union(*marks[-3:])
    return max(dots) - min(dots) <= 2


def drawer_state(window, image):
    """The open drawer's rows, top to bottom as drawn, and the highlighted row's options; None when closed."""
    width, bottom = window.width, window.canvas_height
    left = max(0, width - 300)
    if not match(image.getpixel((left + 4, bottom - 8)), "panel"):
        return None
    for x in range(width - 11, width):
        for y in range(bottom):
            require(match(image.getpixel((x, y)), "panel"), f"drawer content past its right margin at {(x, y)}")
    rows, start, kind = [], None, None
    for y in range(40, bottom + 1):
        rgb = image.getpixel((left + 16, y)) if y < bottom else None
        now = next((name for name in ("body", "focus") if rgb and match(rgb, name)), None)
        if now != kind:
            if kind is not None and y - start >= 20:
                rows.append((start, y, kind))
            start, kind = y, now
    for top, end, kind in rows:
        for x in (*range(left + 13, left + 21), *range(width - 21, width - 13)):
            for y in range(top + 9, end - 9):
                require(match(image.getpixel((x, y)), kind), f"drawer row content spills into its padding at {(x, y)}")
    focused = [index for index, (_, _, kind) in enumerate(rows) if kind == "focus"]
    require(len(focused) == 1, f"expected one highlighted row, got {focused} in {rows}")
    top, end, _ = rows[focused[0]]
    question = (left + 21, top + 4, width - 22, top + 24)
    require(bright_pixels(image, question) >= 10, "highlighted question has no text")
    boxes, run = [], None
    for y in range(top, end):
        inside = match(image.getpixel((left + 25, y)), "panel")
        if inside and run is None:
            run = y
        elif not inside and run is not None:
            if y - run >= 16:
                boxes.append((run, y))
            run = None
    options = []
    x0, x1 = left + 26, width - 26
    for y0, y1 in boxes:
        mid = (y0 + y1) // 2
        outlined = [match(image.getpixel((x, mid)), "selected") for x in (left + 21, width - 22)]
        require(outlined[0] == outlined[1], f"option at y={y0} is only partly outlined")
        # The option's text lines: its label (with any Recommended badge to the right), then its reason.
        lines, start = [], None
        for y in range(y0 + 2, y1 - 1):
            inked = y < y1 - 2 and any(not match(image.getpixel((x, y)), "panel") for x in range(x0, x1))
            if inked and start is None:
                start = y
            elif not inked and start is not None:
                lines.append([start, y])
                start = None
        label = lines[0] if lines else [y0, y0]
        badge = [x for y in range(*label) for x in range(x0, x1) if match(image.getpixel((x, y)), "selected")]
        badge_x = min(badge, default=x1)
        options.append(dict(top=y0, bottom=y1, recommended=outlined[0], lines=lines, badge_x=badge_x,
                            badge_ink=len(badge), label_ink=bright_pixels(image, (x0, label[0], badge_x - 4, label[1])),
                            why_ink=bright_pixels(image, (x0, lines[1][0], x1, lines[1][1])) if len(lines) > 1 else 0))
    after_options = (boxes[-1][1] if boxes else top + 40) + 2
    chips, run = [], None
    for y in range(after_options, end):
        inside = match(image.getpixel((left + 25, y)), "header")
        if inside and run is None:
            run = y
        elif not inside and run is not None:
            label = (left + 28, run, width - 28, y)
            ink = image.crop(label)
            chips.append(dict(click=[left + 36, (run + y) // 2], bounds=list(label),
                              ink=sum(min(rgb) >= 125 for rgb in ink.getdata()),
                              accent=sum(match(rgb, "selected") for rgb in ink.getdata())))
            run = None
    expiry_end = chips[0]["bounds"][1] - 2 if chips else end - 4
    after = (left + 21, after_options, width - 22, expiry_end)
    return dict(rows=[[top, end] for top, end, _ in rows], focused=focused[0], question=list(question),
                options=options, expiry_ink=bright_pixels(image, after) if after[1] < after[3] else 0,
                context=chips, expiry_box=list(after),
                selected=[index for index, (top, end, _) in enumerate(rows)
                          if match(image.getpixel((left + 12, (top + end) // 2)), "selected")])


def canvas_outline(image, width, height):
    region = image.crop((0, 0, width, height))
    accent = Image.new("RGB", region.size, COLORS["selected"])
    return ImageChops.difference(region, accent).convert("L").point(lambda v: 255 if v <= 4 else 0).getbbox()


def prove_drawer(box, viewer, easld, receipt):
    root = box.scratch / "board"
    root.mkdir()
    endpoint, proxy = box.scratch / "easl.sock", box.scratch / "viewer.sock"
    board = seed(box.home, root, DRAWER_CARDS)
    box.identities[board] = "<board>"
    with ExitStack() as stack:
        stack.enter_context(box.daemon("easld", easld, endpoint))
        require(rpc(endpoint, "system.ping") == {"version": 2, "app": "easl"}, "expected easld API v2")
        require(rpc(endpoint, "board.open", root=str(root))["board"] == board, "easld did not open the drawer fixture")
        snapshot = rpc(endpoint, "board.get", board=board)
        require(fields(snapshot) == fields(dict(board=board, root=str(root), revision=REVISION, objects=DRAWER_CARDS)),
                "easld did not load the drawer fixture")
        revisions = [snapshot["revision"]]
        display, viewer_env = software_display(box, stack)
        wire = stack.enter_context(LiveWire(proxy, endpoint))
        started = time.monotonic()
        proc, log = stack.enter_context(box.child("viewer", viewer, "--socket", proxy, "--board", board, env=viewer_env))
        window = Window(box, display, proc)
        shots = {}

        def canvas_box():
            return (0, 0, max(0, window.width - 300), window.canvas_height)

        def step(name, check, *keys):
            nonlocal started
            if keys:
                started = time.monotonic()
                window.xdo("key", "--delay", 20, *keys)
            shots[name] = frame(window, receipt, name, check, started)

        def settled(name):
            time.sleep(0.4)
            require(ImageChops.difference(window.capture(), shots[name]).getbbox() is None,
                    f"{name}: the view kept changing after its checkpoint")

        def closed(image, same_canvas_as=None):
            require(drawer_state(window, image) is None, "drawer is open")
            board_area = (0, 0, window.width, window.canvas_height)
            colors = image.crop(board_area).getcolors(1 << 20)
            drawn = {name: sum(count for count, rgb in colors if match(rgb, name)) for name in ("background", "body")}
            require(drawn["background"] * 3 >= window.width * window.canvas_height and drawn["body"] >= 1000,
                    f"board canvas is not drawn: {drawn}")
            if same_canvas_as is not None:
                require(ImageChops.difference(image.crop(board_area), shots[same_canvas_as].crop(board_area)).getbbox()
                        is None, f"canvas changed since {same_canvas_as}")
            return dict(drawer=False, canvas_pixels=drawn)

        def drawer(row, detail, selected=(), last=False, same_canvas_as=None, outline=None, other_ask_than=None):
            options, expiry = DRAWER_DETAIL[detail]

            def check(image):
                state = drawer_state(window, image)
                require(state is not None, "drawer is closed")
                rows = state["rows"]
                if last:
                    require(state["focused"] == len(rows) - 1 and rows[-1][1] <= window.canvas_height - 12 and
                            len(rows) >= 5, f"highlighted row is not the last row, fully scrolled into view: {state}")
                else:
                    require(state["focused"] == row, f"highlighted row {state['focused']}, expected {row}")
                require(state["selected"] == list(selected), f"selected rows {state['selected']}, expected {selected}")
                seen = state["options"]
                require(len(seen) == len(options), f"{detail}: {len(seen)} options drawn, expected {len(options)}")
                for drawn, (recommended, why) in zip(seen, options):
                    badge = drawn["badge_ink"] >= 10 if recommended else drawn["badge_ink"] == 0
                    require(drawn["recommended"] == recommended and badge, f"{detail}: recommendation drawn wrong: {drawn}")
                    require(drawn["label_ink"] >= 10, f"{detail}: option label not drawn: {drawn}")
                    require(len(drawn["lines"]) == 1 + why and (drawn["why_ink"] >= 10) == why,
                            f"{detail}: option reason drawn wrong: {drawn}")
                require((state["expiry_ink"] >= 10) == expiry, f"{detail}: expiry drawn wrong: {state}")
                expected_chips = [True, False, False, False] if detail in ("obj_ship", "obj_merge") else []
                require(len(state["context"]) == len(expected_chips),
                        f"{detail}: wrong number of context chips: {state['context']}")
                for chip, active in zip(state["context"], expected_chips):
                    accent = chip["accent"] >= 5 if active else chip["accent"] == 0
                    require(chip["ink"] >= 10 and accent,
                            f"{detail}: context label or link not drawn correctly: {chip}")
                if window.width == 220 and expected_chips:
                    for chip in state["context"][2:]:
                        require(ends_with_ellipsis(image, chip["bounds"]),
                                f"{detail}: long context label does not end with an ellipsis: {chip}")
                if other_ask_than is not None:
                    before = shots[other_ask_than]
                    require(ImageChops.difference(image.crop(state["question"]),
                                                  before.crop(drawer_state(window, before)["question"])).getbbox(),
                            f"highlighted question did not change since {other_ask_than}")
                crop = canvas_box()
                if same_canvas_as is not None:
                    require(ImageChops.difference(image.crop(crop), shots[same_canvas_as].crop(crop)).getbbox() is None,
                            f"canvas changed since {same_canvas_as}")
                if outline is not None:
                    bounds = canvas_outline(image, crop[2], crop[3])
                    require(bounds is not None, "no selected object on the canvas")
                    left, top, right, bottom = bounds
                    center = ((left + right) / 2, (top + bottom) / 2)
                    require(abs(right - left - outline) <= 2 and abs(center[0] - crop[2] / 2) <= 1.5 and
                            abs(center[1] - crop[3] / 2) <= 1.5,
                            f"selected object outline {bounds} is not centered beside the drawer")
                    state["outline"] = bounds
                return dict(detail=detail, **state)
            return check

        def host_cancels(id):
            nonlocal started
            started = time.monotonic()
            require(rpc(endpoint, "object.update", id=id, props={"status": "cancelled"})["object"]["id"] == id,
                    "host did not cancel the ask")
            current = rpc(endpoint, "board.get", board=board)
            revisions.append(current["revision"])
            until(f"viewer loads revision {current['revision']}", proc, lambda: require(
                f"board.get loaded board={board} revision={current['revision']} " in log.read_text(), "not yet"))
            return current

        step("01-closed", closed)

        def zoomed(image):
            require(ImageChops.difference(image, shots["01-closed"]).getbbox(), "zoom unchanged")
            return closed(image)

        step("02-closed-25", zoomed, "2")
        # Chords are not shortcuts: none of them may open the drawer, select, move the camera or quit.
        step("03-chords-ignored-h-opens", drawer(0, "obj_ship", same_canvas_as="02-closed-25"),
             "ctrl+h", "ctrl+n", "alt+n", "super+q", "ctrl+q", "alt+Home", "ctrl+1", "alt+Right",
             "shift+h", "shift+q", "shift+Home", "shift+3", "shift+Right", "shift+Down", "h")
        settled("03-chords-ignored-h-opens")

        def click_chip(chip):
            nonlocal started
            started = time.monotonic()
            window.xdo("mousemove", "--window", window.id, *chip["click"], "click", 1)

        drawable, *inert = receipt["frames"]["03-chords-ignored-h-opens"]["context"]
        for chip in inert:
            click_chip(chip)
        step("03a-inert-context", drawer(0, "obj_ship", same_canvas_as="03-chords-ignored-h-opens"))
        settled("03a-inert-context")
        click_chip(drawable)
        step("03b-context-centers-target", drawer(0, "obj_ship", outline=90))
        require(rpc(endpoint, "board.get", board=board) == snapshot, "context clicks changed the board")

        step("04-up-wraps-scrolls", drawer(None, "later", last=True), "Up")
        host_cancels("obj_later_6")
        step("05-live-removal-last-clamps", drawer(None, "later", last=True, other_ask_than="04-up-wraps-scrolls"))
        step("06-down-wraps-top", drawer(0, "obj_ship"), "Down")
        step("07-down", drawer(1, "obj_badge"), "Down")
        step("08-down", drawer(2, "obj_archive"), "Down")
        step("09-up", drawer(1, "obj_badge"), "Up")
        step("10-enter-selects", drawer(1, "obj_badge", selected=[1], outline=115), "Return")
        step("11-n-next", drawer(2, "obj_archive", selected=[2], outline=115), "n")
        step("12-shift-n-previous", drawer(1, "obj_badge", selected=[1], outline=115), "shift+n")
        # Down moves off the selected ask, so a chord that selects, moves, closes or quits shows.
        step("13-down-chords-ignored", drawer(2, "obj_archive", selected=[1], same_canvas_as="12-shift-n-previous"),
             "Down", "ctrl+n", "alt+n", "ctrl+shift+n", "alt+Down", "ctrl+j", "super+k", "ctrl+Return", "alt+h",
             "ctrl+Escape", "super+q", "shift+Down", "shift+j", "shift+Return", "shift+h", "shift+Escape",
             "shift+q", "shift+Home", "shift+3")
        settled("13-down-chords-ignored")
        host_cancels("obj_archive")
        step("14-live-removal-same-row", drawer(2, "obj_merge", selected=[1]))
        last = host_cancels("obj_ship")
        step("15-live-removal-follows-ask", drawer(1, "obj_merge", selected=[0]))

        window.xdo("windowsize", "--sync", window.id, 220, window.height)
        geometry = window.xdo("getwindowgeometry", "--shell", window.id)
        window.width = int(re.search(rb"^WIDTH=(\d+)$", geometry, re.M)[1])
        require(window.width == 220, f"viewer window did not narrow to 220 px: {window.width}")
        step("16-narrow-220", drawer(1, "obj_merge", selected=[0]))
        step("17-h-closes", closed, "h")
        step("18-h-reopens-on-selection", drawer(0, "obj_badge", selected=[0]), "h")
        step("19-escape-closes", lambda image: closed(image, same_canvas_as="17-h-closes"), "Escape")
        window.quit()

        requests = [payload for _, kind, payload in wire.records() if kind == "request"]
        methods = [payload["method"] for payload in requests]
        require(methods == ["events.subscribe"] + ["board.get"] * len(revisions), f"unexpected viewer requests: {methods}")
        require(all(payload["params"]["board"] == board for payload in requests), "viewer named another board")
        require(rpc(endpoint, "board.get", board=board) == last, "viewer changed the board")
        require(not any((box.home / "zmx").glob("*")), "drawer journey created terminal session files")
        receipt["drawer"] = dict(viewer_requests=methods, host_revisions=revisions, board_unchanged_by_viewer=True)


def run_capture_set(args):
    with tempfile.TemporaryDirectory(prefix="easl-viewer-proof-", dir="/tmp") as temp:
        box = Sandbox(Path(temp), None)
        try:
            viewer, easld = (path.resolve(strict=True) for path in (args.viewer, args.easld))
            for path in (viewer, easld):
                require(path.is_file() and os.access(path, os.X_OK), f"not an executable file: {path}")
                with path.open("rb") as file:
                    require(file.read(4) == b"\x7fELF", f"not a native Linux executable: {path}")
            args.out.mkdir(mode=0o700)
            result = capture_set(box, viewer, easld, args.out)
            pending = args.out / ".manifest.json"
            save_json(pending, result)
            pending.replace(args.out / "manifest.json")
        except (AssertionError, ImportError, KeyError, OSError, ValueError, subprocess.SubprocessError,
                KeyboardInterrupt) as error:
            raise SystemExit(box.normalize(str(error))) from None
    print(f"PASS: native X11 capture set in {args.out}")


def main():
    def terminate(_signum, _frame):
        raise KeyboardInterrupt("proof interrupted")

    signal.signal(signal.SIGTERM, terminate)
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("viewer", "easld", "out"):
        parser.add_argument(f"--{flag}", type=Path, required=True)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--capture-set", action="store_true", help="capture six comparison screens instead of replaying")
    modes.add_argument("--drawer", action="store_true", help="replay the Needs-you drawer journey instead")
    args = parser.parse_args()
    for flag in ("viewer", "easld", "out"):
        if not getattr(args, flag).is_absolute():
            parser.error(f"--{flag} must be an absolute path")
    if args.capture_set:
        run_capture_set(args)
        return
    proof, done = ((prove_drawer, "Needs-you drawer journey") if args.drawer
                   else (prove, "native X11 screenshots and API receipt"))
    args.out.mkdir(mode=0o700)
    receipt = {"ok": False, "frames": {}, "viewers": {}, "timing": {
        "first_verified_capture_ms": "viewer launch or input dispatch to first matching X11 window capture; includes capture and retry overhead",
        "viewer_board_get_ms": "viewer diagnostic for reading and decoding board.get",
        "before_board_get_ms / after_board_get_ms": "independent Unix socket round trip to board.get",
    }}
    with tempfile.TemporaryDirectory(prefix="easl-viewer-proof-", dir="/tmp") as temp:
        box = Sandbox(Path(temp), args.out)
        try:
            proof(box, args.viewer.resolve(strict=True), args.easld.resolve(strict=True), receipt)
        except (AssertionError, OSError, ValueError, subprocess.SubprocessError, KeyboardInterrupt) as error:
            receipt["failure"] = box.normalize(str(error))
            raise SystemExit(receipt["failure"]) from None
        else:
            receipt["ok"] = True
        finally:
            save_json(args.out / "receipt.json", receipt)
    print(f"PASS: {done} in {args.out}")


if __name__ == "__main__":
    main()
