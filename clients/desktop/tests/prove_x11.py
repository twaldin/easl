#!/usr/bin/env python3
"""Replay the read-only viewer against a synthetic easld board in a private Xvfb."""

import argparse
from contextlib import ExitStack, contextmanager
import hashlib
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
import time

from PIL import Image, ImageChops


REVISION = 19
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


def seed(home, root, cards=CARDS):
    board = "brd_" + hashlib.sha256(os.fsencode(root)).hexdigest()[:20]
    boards = home / "boards"
    boards.mkdir(exist_ok=True)
    objects = [dict(o, createdAt=STAMP, updatedAt=STAMP, createdBy={"kind": "user"}) for o in cards]
    save_json(boards / f"{board}.json", dict(format=3, id=board, root=str(root),
                                            revision=REVISION, objects=objects))
    return board


def rpc(path, method, **params):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(4)
        client.connect(str(path))
        client.sendall(json.dumps(dict(id=method, method=method, params=params)).encode() + b"\n")
        with client.makefile("rb") as wire:
            line = wire.readline(1 << 20)
    require(line.endswith(b"\n"), f"{method}: missing complete NDJSON reply")
    reply = json.loads(line)
    require(reply.get("id") == method and reply.get("ok") is True, f"{method}: {reply}")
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
        self.board = None

    def normalize(self, text):
        text = text.replace(str(self.scratch), "<scratch>")
        return text.replace(self.board, "<board>") if self.board else text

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
                (self.out / log.name).write_text(self.normalize(log.read_text(errors="replace")),
                                                 encoding="utf-8")

    def run(self, *command, env=None, **options):
        return subprocess.run(command, cwd=self.cwd, env=self.env if env is None else env,
                              capture_output=True, timeout=4, **options)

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
                                               "-screen", "0", "1280x880x24", "-dpi", "96", "-noreset",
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
    failures = [line for line in lines if line.startswith("board.get failed:")]
    stats.update(board_get_loaded=len(loads), board_get_failed=len(failures))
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
        ("16-unavailable-board", "--socket", endpoint, MISSING_BOARD, r"not_found|brd_00000000000000000000"),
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


def prove(box, viewer, easld, receipt):
    root = box.scratch / "board"
    root.mkdir()
    endpoint = box.scratch / "easl.sock"
    board = box.board = seed(box.home, root)
    with ExitStack() as stack:
        daemon, log = stack.enter_context(box.child("easld", easld, "--home", box.home, "--socket", endpoint,
                                                     "--own-terminals=false", "--zmx", box.home / "disabled-zmx"))

        def serving():
            require(endpoint.is_socket() and "easld: serving " in log.read_text(), "daemon socket not ready")

        until("daemon startup", daemon, serving)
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


def main():
    def terminate(_signum, _frame):
        raise KeyboardInterrupt("proof interrupted")

    signal.signal(signal.SIGTERM, terminate)
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("viewer", "easld", "out"):
        parser.add_argument(f"--{flag}", type=Path, required=True)
    args = parser.parse_args()
    for flag in ("viewer", "easld", "out"):
        if not getattr(args, flag).is_absolute():
            parser.error(f"--{flag} must be an absolute path")
    args.out.mkdir(mode=0o700)
    receipt = {"ok": False, "frames": {}, "viewers": {}, "timing": {
        "first_verified_capture_ms": "viewer launch or input dispatch to first matching X11 window capture; includes capture and retry overhead",
        "viewer_board_get_ms": "viewer diagnostic for reading and decoding board.get",
        "before_board_get_ms / after_board_get_ms": "independent Unix socket round trip to board.get",
    }}
    with tempfile.TemporaryDirectory(prefix="easl-viewer-proof-", dir="/tmp") as temp:
        box = Sandbox(Path(temp), args.out)
        try:
            prove(box, args.viewer.resolve(strict=True), args.easld.resolve(strict=True), receipt)
        except (AssertionError, OSError, ValueError, subprocess.SubprocessError, KeyboardInterrupt) as error:
            receipt["failure"] = box.normalize(str(error))
            raise SystemExit(receipt["failure"]) from None
        else:
            receipt["ok"] = True
        finally:
            save_json(args.out / "receipt.json", receipt)
    print(f"PASS: native X11 screenshots and API receipt in {args.out}")


if __name__ == "__main__":
    main()
